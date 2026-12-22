//! tess's command line and main loop.

use std::ffi::{OsStr, OsString};
use std::io::{ErrorKind, IsTerminal as _, Read, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::{Colors, Viewer};
use crate::config::{self, Config};
use crate::highlight::{self, Language};
use crate::resume::Reporter;
use crate::terminal::reader::Reader;
use crate::terminal::{self, ANSWER_WAIT, Mouse, Took};
use crate::tool::{self, Launch};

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

/// The language that `--lang` names: a name or an extension, as the
/// info string of a code block in Markdown gives it, or a file's name.
fn lang(name: &str) -> Result<Lang, String> {
    let lang = if matches!(name.to_lowercase().as_str(), "text" | "plain" | "none") {
        None
    } else {
        // Markdown would take the first word of several.
        let word = !name.is_empty() && !name.contains(|c: char| c.is_whitespace() || c == ',');
        let lang = word
            .then(|| highlight::language_for_info(name).or_else(|| Language::for_path(name)))
            .flatten();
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
    Resize,
    /// The next piece of a pipe's text.
    Piece(Vec<u8>),
    /// The pipe has closed, or couldn't be read, and why.
    End(Option<String>),
    /// The file changed, and this is what it holds now, or why it
    /// couldn't be read.
    File(std::io::Result<Vec<u8>>),
    Config(Result<Config, String>),
    Lexed(Colors),
}

/// Where the text comes from.
enum Input {
    /// A file, which is read at once and watched for changes.
    File(PathBuf, Vec<u8>),
    /// Something to read a piece at a time, as it comes: standard input,
    /// or a file that isn't a regular one, such as a named pipe or the
    /// `<(...)` of a shell. Its path, if it has one, may name its
    /// language.
    Pipe(Option<PathBuf>, Box<dyn Read + Send>),
    /// Text read before the terminal was set up, from standard input when
    /// that's the terminal too.
    Read(Vec<u8>),
}

/// Open what the command line names.
fn open(file: Option<PathBuf>) -> Result<Input> {
    let stdin = || -> Result<Input> {
        // The keys come from the terminal too, so the text has to come
        // first, up to the end of the input (Ctrl+D).
        if std::io::stdin().is_terminal() {
            let mut bytes = Vec::new();
            std::io::stdin()
                .read_to_end(&mut bytes)
                .context("could not read standard input")?;
            return Ok(Input::Read(bytes));
        }
        Ok(Input::Pipe(None, Box::new(std::io::stdin())))
    };
    match file {
        Some(p) if p.as_os_str() == "-" => stdin(),
        Some(p) => {
            let mut f = std::fs::File::open(&p)
                .with_context(|| format!("could not read {}", p.display()))?;
            let meta = f
                .metadata()
                .with_context(|| format!("could not read {}", p.display()))?;
            if meta.is_dir() {
                bail!("{} is a folder", p.display());
            }
            if !meta.is_file() {
                return Ok(Input::Pipe(Some(p), Box::new(f)));
            }
            let mut bytes = Vec::new();
            f.read_to_end(&mut bytes)
                .with_context(|| format!("could not read {}", p.display()))?;
            Ok(Input::File(p, bytes))
        }
        None if !std::io::stdin().is_terminal() => stdin(),
        None => bail!("give it a file to show, or pipe text to it"),
    }
}

async fn run(launch: &Launch, cli: Cli) -> Result<()> {
    let source = open(cli.file)?;
    if !std::io::stdout().is_terminal() {
        return copy(source);
    }
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let (tx, mut changes) = unbounded_channel::<Next>();
    // The file that `r` reads again and that's watched, if it's one that
    // can be read again, and the path that names the language, if there's
    // one.
    let (file, path) = match &source {
        Input::File(p, _) => (Some(p.clone()), Some(p.clone())),
        Input::Pipe(p, _) => (None, p.clone()),
        Input::Read(_) => (None, None),
    };
    let name = path
        .as_ref()
        .map_or_else(|| "standard input".to_owned(), |p| p.display().to_string());
    let mut viewer = Viewer::new(name, cfg);
    viewer.numbers = cli.line_numbers;
    viewer.path.clone_from(&file);
    if let Some(e) = config_error {
        viewer.message = Some((e, true));
    }
    match source {
        Input::File(_, bytes) | Input::Read(bytes) => {
            viewer.push(&bytes);
            viewer.end();
        }
        Input::Pipe(_, from) => {
            viewer.loading = true;
            stream(from, tx.clone())?;
        }
    }
    // A file's name or its `#!` line picks its language, unless the
    // command line names one. A pipe has only its name, if it has one.
    let lang = match &cli.lang {
        Some(l) => l.lang,
        None => path.as_ref().and_then(|p| {
            let text = file.as_ref().map(|_| viewer.text().as_str());
            highlight::language_of(&p.to_string_lossy(), text.as_slice())
        }),
    };
    viewer.lang = lang;

    let mut watchers = Vec::new();
    if let Some(p) = config_path
        .as_deref()
        .filter(|p| p.parent().is_some_and(|d| d.is_dir()))
    {
        let tx = tx.clone();
        // Without a watcher, the config stays as it was, which is all
        // that matters here.
        if let Ok((w, run)) = config::watch(p, move |c| {
            let _ = tx.send(Next::Config(c));
        }) {
            watchers.push(w);
            tokio::spawn(run);
        }
    }
    if let Some(p) = &file {
        let tx = tx.clone();
        match config::watch_file(p, move |r| {
            let _ = tx.send(Next::File(r));
        }) {
            Ok((w, run)) => {
                watchers.push(w);
                tokio::spawn(run);
            }
            Err(e) => {
                viewer.message = Some((format!("Changes to the file won't show: {e:#}"), true));
            }
        }
    }

    // The terminal may start the command again somewhere else, so the
    // file goes by its full path. Text from a pipe can't come back.
    let full = file
        .as_ref()
        .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()));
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
    let report = || {
        if let Some(r) = &resume {
            terminal::write_raw(&r.report());
        }
    };

    let mut winch = signal(SignalKind::window_change())?;
    terminal::install_panic_hook();
    // tess takes the mouse for the wheel, and selects text itself.
    let mut term = terminal::setup(Mouse::Capture).context("could not set up the terminal")?;
    let mut input = match Reader::start() {
        Ok(input) => input,
        Err(e) => {
            terminal::restore();
            return Err(anyhow::Error::from(e).context("could not read from the terminal"));
        }
    };

    let result = async {
        // Draw the first frame in the terminal's colors, if it answers in
        // time.
        input.ask(true);
        if let Some(a) = input.wait_for_answers(ANSWER_WAIT).await? {
            viewer.set_terminal_colors(terminal::answered(&mut input, &a)?);
        }
        report();
        let mut title = None;
        let mut pointer = "default";
        loop {
            if let Some(job) = viewer.lex() {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let colors = crate::util::blocking(move || job.run()).await;
                    let _ = tx.send(Next::Lexed(colors));
                });
            }
            crossterm::execute!(term.backend_mut(), BeginSynchronizedUpdate)?;
            term.draw(|f| super::draw::draw(&mut viewer, f))?;
            crossterm::execute!(term.backend_mut(), EndSynchronizedUpdate)?;
            let t = viewer.title();
            if t != title {
                terminal::set_title(t.as_deref());
                title = t;
            }
            let shape = viewer.pointer();
            if shape != pointer {
                terminal::set_pointer(shape);
                pointer = shape;
            }
            if let Some(text) = viewer.clipboard.take() {
                terminal::copy(&text);
            }

            let next = tokio::select! {
                i = input.next() => {
                    let i = i.context("could not read from the terminal")?;
                    Next::Terminal(terminal::take(&mut input, i)?)
                }
                Some(()) = winch.recv() => Next::Resize,
                Some(change) = changes.recv() => change,
            };
            apply(&mut viewer, next);
            // Take in what else has come, such as more pieces of a pipe,
            // before drawing again, but not so much that the keys wait.
            for _ in 0..DRAIN {
                match changes.try_recv() {
                    Ok(next) => apply(&mut viewer, next),
                    Err(_) => break,
                }
            }
            if viewer.quit {
                break;
            }
            if std::mem::take(&mut viewer.reload) {
                match &viewer.path {
                    Some(p) => match tokio::fs::read(p).await {
                        Ok(bytes) => viewer.set_text(&bytes),
                        Err(e) => {
                            viewer.message = Some((format!("Couldn't read the file: {e}"), true));
                        }
                    },
                    None => {
                        viewer.message = Some(("A pipe can't be read again".into(), false));
                    }
                }
            }
            if std::mem::take(&mut viewer.suspend) {
                input.stop();
                terminal::restore();
                let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTSTP);
                terminal::resume(&mut term)?;
                report();
                input.resume()?;
                input.ask(true);
                if let Some(a) = input.wait_for_answers(ANSWER_WAIT).await? {
                    viewer.set_terminal_colors(terminal::answered(&mut input, &a)?);
                }
                // Restoring the terminal gave back its title and its
                // pointer.
                title = None;
                pointer = "default";
            }
        }
        anyhow::Ok(())
    }
    .await;

    if viewer.quit
        && let Some(r) = &resume
    {
        terminal::write_raw(&r.clear());
    }
    input.stop();
    terminal::restore();
    drop(watchers);
    result
}

/// How many more events the main loop takes in after one before it
/// draws again. With pieces of 64 KiB, that's up to 16 MiB of a pipe's
/// text.
const DRAIN: usize = 256;

/// How much of a pipe to read at a time.
const PIECE: usize = 64 << 10;

fn apply(viewer: &mut Viewer, next: Next) {
    match next {
        Next::Terminal(Took::Event(e)) => viewer.handle(&e),
        Next::Terminal(Took::Colors(c)) => viewer.set_terminal_colors(c),
        // The next frame lays the text out for the new size.
        Next::Terminal(Took::Nothing) | Next::Resize => {}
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
            loop {
                match from.read(&mut buf) {
                    Ok(0) => {
                        let _ = tx.send(Next::End(None));
                        return;
                    }
                    Ok(n) => {
                        if tx.send(Next::Piece(buf[..n].to_vec())).is_err() {
                            return;
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::Interrupted => {}
                    Err(e) => {
                        let _ = tx.send(Next::End(Some(e.to_string())));
                        return;
                    }
                }
            }
        })
        .context("could not start reading")?;
    Ok(())
}

/// Copy the text to standard output as it is, as `cat` would, for when
/// that isn't a terminal.
fn copy(input: Input) -> Result<()> {
    let mut out = std::io::stdout().lock();
    let r = match input {
        Input::File(_, bytes) | Input::Read(bytes) => out.write_all(&bytes),
        Input::Pipe(_, mut from) => std::io::copy(&mut from, &mut out).map(|_| ()),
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
