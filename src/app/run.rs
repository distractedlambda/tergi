//! tergi's main loop.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::Parser;
use crossterm::event::Event;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use tokio::signal::unix::{SignalKind, signal};

use crate::app::{App, AppEvent, REFRESH_ALL, Repo, Suspend};
use crate::config::Config;
use crate::program_status::Status;
use crate::resume::Reporter;
use crate::state::Store;
use crate::terminal::parse::Input;
use crate::terminal::reader::Reader;
use crate::terminal::{self, ANSWER_WAIT, Mouse, Took};
use crate::tool::{self, Launch};

/// Yet another terminal Git client.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The repository to open. Defaults to the current directory.
    path: Option<PathBuf>,
}

/// Run tergi with the arguments after its name.
pub fn main(launch: &Launch, args: Vec<OsString>) -> ExitCode {
    let cli: Cli = tool::parse(launch, args);
    let path = cli.path.unwrap_or_else(|| PathBuf::from("."));
    tool::run(launch.tool, run(launch, &path))
}

async fn run(launch: &Launch, path: &Path) -> Result<()> {
    let repo = Repo::open(path).await?;
    let resume = Reporter::from_env(Some(&launch.command(&[repo.workdir.as_os_str()])));
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let mut app = App::new(repo, cfg, config_error);
    app.config_path = config_path;
    app.store = Store::default_path().map(|p| Store::new(p, &app.repo.common_dir));
    serve(app, resume).await
}

/// Run `app` in the terminal until the user quits. This is tergi's main
/// loop, and terdiff's, which is the same App without a repository.
/// `resume` tells the terminal how to start the tool again, if it can.
pub async fn serve(mut app: App, resume: Option<Reporter>) -> Result<()> {
    let report = || {
        if let Some(r) = &resume {
            terminal::write_raw(&r.report());
        }
    };
    let mut winch = signal(SignalKind::window_change())?;
    terminal::install_panic_hook();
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
            app.set_terminal_colors(terminal::answered(&mut input, &a)?);
        }
        app.start();
        report();
        let mut pointer = "default";
        let mut cursor_mode = None;
        // The title we set, and the status the terminal last heard. Before
        // the first report, the terminal has none from us, which is as
        // good as idle.
        let mut title = None;
        let mut status = Status::default();
        loop {
            crossterm::execute!(term.backend_mut(), BeginSynchronizedUpdate)?;
            term.draw(|f| crate::ui::draw::draw(&mut app, f))?;
            crossterm::execute!(term.backend_mut(), EndSynchronizedUpdate)?;
            let shape = app.pointer_shape();
            if shape != pointer {
                terminal::set_pointer(shape);
                pointer = shape;
            }
            let mode = app.cursor_mode();
            if mode != cursor_mode {
                terminal::set_cursor_shape(mode);
                cursor_mode = mode;
            }
            let t = app.title();
            if t != title {
                terminal::set_title(t.as_deref());
                title = t;
            }
            let s = app.program_status();
            if s != status {
                terminal::write_raw(&s.report());
                status = s;
            }

            let next = tokio::select! {
                ev = app.next() => Next::App(ev),
                i = input.next() => Next::Terminal(i.context("could not read from the terminal")?),
                Some(()) = winch.recv() => Next::Resize,
            };
            match next {
                Next::App(Some(ev)) => app.handle(ev),
                Next::App(None) => break,
                Next::Terminal(i) => take(&mut app, &mut input, i)?,
                Next::Resize => {
                    let (w, h) = crossterm::terminal::size()?;
                    app.handle(AppEvent::Input(Event::Resize(w, h)));
                }
            }
            // Handle everything that piled up before drawing again, so a
            // burst of mouse moves doesn't cause a burst of redraws.
            for _ in 0..1000 {
                match app.try_recv() {
                    Some(ev) => app.handle(ev),
                    None => break,
                }
            }
            if let Some(text) = app.clipboard.take() {
                terminal::copy(&text);
            }
            if app.quit {
                break;
            }
            if let Some(s) = app.suspend.take() {
                // So that we don't take keys meant for the editor.
                input.stop();
                terminal::restore();
                let r = match s {
                    Suspend::Stop => {
                        let _ = signal_hook::low_level::raise(signal_hook::consts::SIGTSTP);
                        Ok(())
                    }
                    Suspend::Edit(file) => edit(&app.repo, &file).await,
                };
                terminal::resume(&mut term)?;
                // While we were away, another program may have told the
                // terminal how to bring it back in our place.
                report();
                input.resume()?;
                // The terminal's colors may have changed in the meantime.
                input.ask(true);
                if let Some(a) = input.wait_for_answers(ANSWER_WAIT).await? {
                    app.set_terminal_colors(terminal::answered(&mut input, &a)?);
                }
                pointer = "default";
                cursor_mode = None;
                // Restoring the terminal gave back its title. The terminal
                // dropped a working or blocked status when another program
                // took the foreground, so that goes out again too.
                title = None;
                status = Status::default();
                if let Err(e) = r {
                    app.show_error("Couldn't run the editor", &e);
                }
                app.refresh(REFRESH_ALL);
            }
        }
        Ok(())
    }
    .await;

    if app.quit
        && let Some(r) = &resume
    {
        terminal::write_raw(&r.clear());
    }
    input.stop();
    terminal::restore();
    app.finish_saving().await;
    result
}

/// What the main loop waits for.
enum Next {
    App(Option<AppEvent>),
    Terminal(Input),
    Resize,
}

/// Handle what the terminal sent.
fn take(app: &mut App, input: &mut Reader, i: Input) -> Result<()> {
    match terminal::take(input, i)? {
        Took::Event(e) => app.handle(AppEvent::Input(e)),
        Took::Colors(c) => app.set_terminal_colors(c),
        Took::Nothing => {}
    }
    Ok(())
}

/// Open a file in the user's editor, as configured for git.
async fn edit(repo: &Repo, file: &Path) -> Result<()> {
    let editor = repo.git.editor().await.unwrap_or_else(|_| "vi".into());
    // The setting is a shell command, as bytes, since it can name a program
    // by a path that isn't UTF-8.
    let script = [editor.as_bytes(), b" \"$@\""].concat();
    let status = tokio::process::Command::new("sh")
        .arg("-c")
        .arg(OsString::from_vec(script))
        .arg("editor")
        .arg(file)
        .current_dir(&repo.workdir)
        .env_remove(crate::resume::TOKEN)
        .status()
        .await
        .context("could not start the editor")?;
    if !status.success() {
        anyhow::bail!("the editor exited with {status}");
    }
    Ok(())
}
