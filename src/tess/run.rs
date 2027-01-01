//! tess's command line and main loop.

use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal as _, Read, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{Colors, Viewer};
use crate::config::{self, Config};
use crate::highlight::{self, Language};
use crate::resume::Reporter;
use crate::terminal::session::Session;
use crate::terminal::{self, Mouse, Took};
use crate::tool::{self, Launch};
use crate::ui::edge;

/// Page through text in the terminal, scrolling long lines sideways.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The file to show. `-` reads standard input, and so does no file
    /// when standard input isn't a terminal.
    file: Option<PathBuf>,
    /// Color the text as code in LANG: a language's name or a file
    /// extension that it has, such as `rust` or `rs`, or `text` for no
    /// colors. Without it, a file's name or its `#!` line picks the
    /// language, and standard input gets no colors.
    #[arg(short, long, value_name = "LANG", value_parser = lang)]
    lang: Option<Lang>,
    /// Show line numbers, which `#` shows and hides too.
    #[arg(short = 'N', long)]
    line_numbers: bool,
}

/// A language that `--lang` names, or none, as it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Lang {
    lang: Option<Language>,
    name: String,
}

/// The language that `--lang` names: a name or an extension, as for a
/// code block in Markdown, or a file's name.
fn lang(name: &str) -> Result<Lang, String> {
    let lang = if matches!(name.to_lowercase().as_str(), "text" | "plain" | "none") {
        None
    } else {
        let lang = Language::named(name).or_else(|| Language::for_path(name));
        Some(lang.ok_or("tess has no colors for that language")?)
    };
    Ok(Lang {
        lang,
        name: name.to_owned(),
    })
}

/// Run tess with the arguments after its name.
pub fn main(launch: &Launch, args: Vec<OsString>) -> ExitCode {
    let cli: Cli = tool::parse(launch, args);
    tool::run(launch.tool, run(launch, cli))
}

/// What the main loop waits for.
enum Next {
    Terminal(Took),
    /// The next piece of a pipe's text.
    Piece(Vec<u8>),
    /// The pipe has closed, or couldn't be read, and why.
    End(Option<String>),
    /// The file changed, and this is what it holds now, or why it
    /// couldn't be read.
    File(std::io::Result<Vec<u8>>),
    Config(Result<Config, String>),
    Lexed(Colors),
    /// A drag that's held at an edge scrolls again.
    Drag,
}

/// The text to show.
enum Input {
    /// Text that was read at once: a file's, or what came from standard
    /// input when that's the terminal too.
    Whole(Vec<u8>),
    /// Something to read a piece at a time, as it comes: standard input,
    /// or a file that isn't a regular one, such as a named pipe or the
    /// `<(...)` of a shell.
    Pipe(Box<dyn Read + Send>),
}

/// Open what the command line names, and give its path, if it has one.
fn open(file: Option<PathBuf>) -> Result<(Option<PathBuf>, Input)> {
    let mut stdin = std::io::stdin();
    if file.is_none() && stdin.is_terminal() {
        bail!("give it a file to show, or pipe text to it");
    }
    let mut bytes = Vec::new();
    let Some(p) = file.filter(|p| p.as_os_str() != "-") else {
        if !stdin.is_terminal() {
            return Ok((None, Input::Pipe(Box::new(stdin))));
        }
        // The keys come from the terminal too, so the text has to come
        // first, up to the end of the input (Ctrl+D).
        stdin
            .read_to_end(&mut bytes)
            .context("could not read standard input")?;
        return Ok((None, Input::Whole(bytes)));
    };
    let why = || format!("could not read {}", p.display());
    let mut f = std::fs::File::open(&p).with_context(why)?;
    let meta = f.metadata().with_context(why)?;
    if meta.is_dir() {
        bail!("{} is a folder", p.display());
    }
    let input = if meta.is_file() {
        f.read_to_end(&mut bytes).with_context(why)?;
        Input::Whole(bytes)
    } else {
        Input::Pipe(Box::new(f))
    };
    Ok((Some(p), input))
}

async fn run(launch: &Launch, cli: Cli) -> Result<()> {
    let (path, input) = open(cli.file)?;
    if !std::io::stdout().is_terminal() {
        return copy(input);
    }
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let (tx, mut changes) = unbounded_channel::<Next>();
    let name = path
        .as_ref()
        .map_or_else(|| "standard input".to_owned(), |p| p.display().to_string());
    // The file that `r` reads again and that's watched, if it can be read
    // again.
    let file = path.as_deref().filter(|_| matches!(input, Input::Whole(_)));
    let mut viewer = Viewer::new(name, cfg);
    viewer.numbers = cli.line_numbers;
    if let Some(e) = config_error {
        viewer.message = Some((e, true));
    }
    match input {
        Input::Whole(bytes) => {
            viewer.push(&bytes);
            viewer.end();
        }
        Input::Pipe(from) => {
            viewer.loading = true;
            stream(from, tx.clone())?;
        }
    }
    // A file's name or its `#!` line picks its language, unless the
    // command line names one. A pipe has only its name, if it has one,
    // since none of its text has come yet.
    viewer.lang = match &cli.lang {
        Some(l) => l.lang,
        None => path
            .as_ref()
            .and_then(|p| highlight::language_of(&p.to_string_lossy(), &[viewer.text().as_str()])),
    };

    let to_loop = tx.clone();
    let _config_watcher = config::follow(config_path.as_deref(), move |c| {
        let _ = to_loop.send(Next::Config(c));
    });
    let mut _file_watcher = None;
    if let Some(p) = file {
        let tx = tx.clone();
        match config::watch_file(p, move |r| {
            let _ = tx.send(Next::File(r));
        }) {
            Ok((w, run)) => {
                _file_watcher = Some(w);
                tokio::spawn(run);
            }
            Err(e) => {
                viewer.message = Some((format!("Changes to the file won't show: {e:#}"), true));
            }
        }
    }

    // The terminal may start the command again somewhere else, so the
    // file goes by its full path. Text from a pipe can't come back.
    let full = file.map(|p| std::path::absolute(p).unwrap_or_else(|_| p.to_owned()));
    let lang_arg = cli
        .lang
        .map(|l| OsString::from(format!("--lang={}", l.name)));
    let command = full.as_ref().map(|p| {
        let mut args: Vec<&OsStr> = Vec::new();
        if cli.line_numbers {
            args.push(OsStr::new("--line-numbers"));
        }
        args.extend(lang_arg.as_deref());
        args.push(p.as_os_str());
        launch.command(&args)
    });
    let resume = Reporter::from_env(command.as_deref());

    // tess takes the mouse for the wheel, and selects text itself.
    let mut session = Session::start(Mouse::Capture)?;
    // Draw the first frame in the terminal's colors, if it answers in time.
    let colors = session.colors().await?;
    apply(&mut viewer, Next::Terminal(colors));
    session.set_resume(resume);
    loop {
        if let Some(job) = viewer.lex() {
            let tx = tx.clone();
            tokio::spawn(async move {
                let colors = crate::util::blocking(move || job.run()).await;
                let _ = tx.send(Next::Lexed(colors));
            });
        }
        session.draw(|f| super::draw::draw(&mut viewer, f))?;
        session.show(viewer.title(), viewer.pointer());
        if let Some(text) = viewer.clipboard.take() {
            terminal::copy(&text);
        }

        let next = tokio::select! {
            took = session.next() => Next::Terminal(took?),
            Some(change) = changes.recv() => change,
            () = edge::wait(viewer.drag_due()) => Next::Drag,
        };
        match next {
            Next::Terminal(took) => {
                for took in session.burst(took)? {
                    apply(&mut viewer, Next::Terminal(took));
                }
            }
            next => apply(&mut viewer, next),
        }
        // Take in what else has come, such as more pieces of a pipe,
        // before drawing again, but not so much that the keys wait.
        for _ in 0..DRAIN {
            match changes.try_recv() {
                Ok(next) => apply(&mut viewer, next),
                Err(_) => break,
            }
        }
        if viewer.quit {
            session.quit();
            return Ok(());
        }
        if std::mem::take(&mut viewer.reload) {
            match file {
                Some(p) => {
                    let read = tokio::fs::read(p).await;
                    apply(&mut viewer, Next::File(read));
                }
                None => viewer.message = Some(("A pipe can't be read again".into(), false)),
            }
        }
        if std::mem::take(&mut viewer.suspend) {
            let colors = session.suspend().await?;
            apply(&mut viewer, Next::Terminal(colors));
        }
    }
}

/// How many more events the main loop takes in after one before it
/// draws again. With pieces of 64 KiB, that's up to 16 MiB of a pipe's
/// text.
const DRAIN: usize = 256;

/// How much of a pipe to read at a time.
const PIECE: usize = 64 << 10;

fn apply(viewer: &mut Viewer, next: Next) {
    match next {
        // A new size needs nothing, since each frame lays the text out for
        // the size there is.
        Next::Terminal(Took::Event(e)) => viewer.handle(&e),
        Next::Terminal(Took::Colors(c)) => viewer.set_terminal_colors(c),
        Next::Terminal(Took::Nothing) => {}
        Next::Piece(bytes) => viewer.push(&bytes),
        Next::End(e) => {
            viewer.end();
            if let Some(e) = e {
                viewer.message = Some((format!("Couldn't read the rest: {e}"), true));
            }
        }
        Next::File(Ok(bytes)) => viewer.set_text(&bytes),
        Next::File(Err(e)) => {
            viewer.message = Some((format!("Couldn't read the file again: {e}"), true));
        }
        Next::Config(Ok(cfg)) => viewer.set_config(cfg),
        Next::Config(Err(e)) => viewer.message = Some((e, true)),
        Next::Lexed(colors) => viewer.set_colors(colors),
        Next::Drag => viewer.drag_on(Instant::now()),
    }
}

/// Read a pipe on a thread of its own, and send what comes to the main
/// loop. Reading blocks, and a pipe may never end. The thread stops at
/// the end of the pipe or when tess quits, though it may wait for the
/// next piece first.
fn stream(mut from: Box<dyn Read + Send>, tx: UnboundedSender<Next>) -> Result<()> {
    std::thread::Builder::new()
        .name("tess-input".into())
        .spawn(move || {
            let mut buf = vec![0; PIECE];
            let error = loop {
                match from.read(&mut buf) {
                    Ok(0) => break None,
                    Ok(n) => {
                        if tx.send(Next::Piece(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => break Some(e.to_string()),
                }
            };
            let _ = tx.send(Next::End(error));
        })
        .context("could not start reading")?;
    Ok(())
}

/// Copy the text to standard output as it is, as `cat` would, for when
/// that isn't a terminal.
fn copy(input: Input) -> Result<()> {
    let mut out = std::io::stdout().lock();
    let r = match input {
        Input::Whole(bytes) => out.write_all(&bytes),
        Input::Pipe(mut from) => std::io::copy(&mut from, &mut out).map(|_| ()),
    };
    match r.and_then(|()| out.flush()) {
        // Whatever reads it, such as `head`, has all it wanted.
        Err(e) if e.kind() == ErrorKind::BrokenPipe => Ok(()),
        r => r.context("could not write to standard output"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_languages_as_code_blocks_do() {
        let named = |n: &str| lang(n).map(|l| l.lang);
        assert_eq!(named("rust"), Ok(Some(Language::Rust)));
        assert_eq!(named("rs"), Ok(Some(Language::Rust)));
        assert_eq!(named("Python"), Ok(Some(Language::Python)));
        assert_eq!(named("c++"), Ok(Some(Language::Cpp)));
        assert_eq!(named("Makefile"), Ok(Some(Language::Makefile)));
        // A file's name works too.
        assert_eq!(named("Cargo.lock"), Ok(Some(Language::Toml)));
        assert_eq!(named("build.gradle.kts"), Ok(Some(Language::Kotlin)));
        assert_eq!(named("text"), Ok(None));
        assert_eq!(named("None"), Ok(None));
        assert!(named("cobol").is_err());
        assert!(named("rust python").is_err());
        assert!(named("").is_err());
        assert_eq!(lang("RS").map(|l| l.name), Ok("RS".to_owned()));
    }
}
