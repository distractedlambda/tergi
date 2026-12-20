//! terdown's command line and main loop.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::unbounded_channel;

use super::Viewer;
use crate::config::{self, Config};
use crate::resume::Reporter;
use crate::terminal::reader::Reader;
use crate::terminal::{self, ANSWER_WAIT, Mouse, Took};
use crate::theme::Theme;
use crate::tool::{self, Launch};
use crate::ui::markdown;

/// Read Markdown in the terminal.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The file to read. `-` reads standard input, and so does no file
    /// when standard input isn't a terminal.
    file: Option<PathBuf>,
}

/// Where the document comes from.
enum Source {
    File(PathBuf),
    Stdin,
}

/// Run terdown with the arguments after its name.
pub fn main(launch: &Launch, args: Vec<OsString>) -> ExitCode {
    let cli: Cli = tool::parse(launch, args);
    tool::run(launch.tool, run(launch, cli))
}

/// What the main loop waits for.
enum Next {
    Terminal(Took),
    Resize,
    /// The file changed, and this is what it holds now, or why it
    /// couldn't be read.
    File(std::io::Result<Vec<u8>>),
    Config(Result<Config, String>),
}

/// The file's bytes as text. Markdown is text, but a file that isn't
/// UTF-8 should still show what it can.
fn text(bytes: Vec<u8>) -> String {
    String::from_utf8(bytes).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

async fn run(launch: &Launch, cli: Cli) -> Result<()> {
    let source = match cli.file {
        Some(p) if p.as_os_str() == "-" => Source::Stdin,
        Some(p) => Source::File(p),
        None if !std::io::stdin().is_terminal() => Source::Stdin,
        None => bail!("give it a file to read, or pipe a document to it"),
    };
    let (name, bytes) = match &source {
        Source::File(p) => {
            let bytes =
                std::fs::read(p).with_context(|| format!("could not read {}", p.display()))?;
            (p.display().to_string(), bytes)
        }
        Source::Stdin => {
            let mut bytes = Vec::new();
            std::io::stdin()
                .read_to_end(&mut bytes)
                .context("could not read standard input")?;
            ("standard input".to_owned(), bytes)
        }
    };
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    if !std::io::stdout().is_terminal() {
        return print(&text(bytes), &cfg);
    }

    // The terminal may start the command again somewhere else, so the
    // file goes by its full path. Standard input can't come back.
    let path = match &source {
        Source::File(p) => Some(std::path::absolute(p).unwrap_or_else(|_| p.clone())),
        Source::Stdin => None,
    };
    let command = path.as_ref().map(|p| launch.command(&[p.as_os_str()]));
    let resume = Reporter::from_env(command.as_deref());
    let report = || {
        if let Some(r) = &resume {
            terminal::write_raw(&r.report());
        }
    };

    let mut viewer = Viewer::new(name, text(bytes), cfg);
    if let Some(e) = config_error {
        viewer.message = Some((e, true));
    }

    // Changes to the file and to the config come in on one channel.
    let (tx, mut changes) = unbounded_channel::<Next>();
    let mut watchers = Vec::new();
    if let Some(p) = &path {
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

    let mut winch = signal(SignalKind::window_change())?;
    terminal::install_panic_hook();
    let mut term = terminal::setup(Mouse::Wheel).context("could not set up the terminal")?;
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
        loop {
            crossterm::execute!(term.backend_mut(), BeginSynchronizedUpdate)?;
            term.draw(|f| super::draw::draw(&mut viewer, f))?;
            crossterm::execute!(term.backend_mut(), EndSynchronizedUpdate)?;
            let t = viewer.title();
            if t != title {
                terminal::set_title(t.as_deref());
                title = t;
            }

            let next = tokio::select! {
                i = input.next() => {
                    let i = i.context("could not read from the terminal")?;
                    Next::Terminal(terminal::take(&mut input, i)?)
                }
                Some(()) = winch.recv() => Next::Resize,
                Some(change) = changes.recv() => change,
            };
            match next {
                Next::Terminal(Took::Event(e)) => viewer.handle(&e),
                Next::Terminal(Took::Colors(c)) => viewer.set_terminal_colors(c),
                Next::Terminal(Took::Nothing) => {}
                // The next frame lays the document out for the new size.
                Next::Resize => {}
                Next::File(Ok(bytes)) => viewer.set_text(text(bytes)),
                Next::File(Err(e)) => {
                    viewer.message = Some((format!("Couldn't read the file again: {e}"), true));
                }
                Next::Config(Ok(cfg)) => viewer.set_config(cfg),
                Next::Config(Err(e)) => viewer.message = Some((e, true)),
            }
            if viewer.quit {
                break;
            }
            if std::mem::take(&mut viewer.reload) {
                match &path {
                    Some(p) => match tokio::fs::read(p).await {
                        Ok(bytes) => viewer.set_text(text(bytes)),
                        Err(e) => {
                            viewer.message = Some((format!("Couldn't read the file: {e}"), true));
                        }
                    },
                    None => {
                        viewer.message = Some(("Standard input can't be read again".into(), false));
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
                // Restoring the terminal gave back its title.
                title = None;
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

/// Write the document to standard output as plain text, wrapped to the
/// text width, for when it isn't a terminal.
fn print(text: &str, cfg: &Config) -> Result<()> {
    let theme = Theme::default();
    let doc = markdown::document(text, cfg.terdown.text_width, &theme, false);
    let mut out = std::io::stdout().lock();
    for line in doc.lines {
        let r = writeln!(out, "{}", line.to_string().trim_end());
        match r {
            // Whatever reads it, such as `head`, has all it wanted.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
            r => r.context("could not write to standard output")?,
        }
    }
    Ok(())
}
