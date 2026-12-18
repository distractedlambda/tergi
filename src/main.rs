use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use crossterm::event::Event;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use tokio::signal::unix::{SignalKind, signal};

use tergi::app::{App, AppEvent, REFRESH_ALL, Repo, Suspend};
use tergi::config::Config;
use tergi::program_status::Status;
use tergi::resume::Reporter;
use tergi::state::Store;
use tergi::terminal;
use tergi::terminal::parse::{Answers, Input};
use tergi::terminal::reader::Reader;

/// Yet another terminal Git client.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The repository to open. Defaults to the current directory.
    path: Option<PathBuf>,
}

fn main() -> ExitCode {
    // Arguments and the socket path can be paths that aren't UTF-8, so
    // they are read as they are. `std::env::args` would panic on them.
    let args: Vec<OsString> = std::env::args_os().collect();
    // Modes used when git calls back into tergi.
    if args.get(1).is_some_and(|a| a == "__seq-editor") && args.len() >= 4 {
        return match tergi::git::rebase::seq_editor_main(Path::new(&args[2]), Path::new(&args[3])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tergi: {e:#}");
                ExitCode::FAILURE
            }
        };
    }

    let cli = Cli::parse();
    let path = cli.path.unwrap_or_else(|| PathBuf::from("."));
    let result = tokio::runtime::Runtime::new()
        .context("could not start the async runtime")
        .and_then(|rt| {
            let r = rt.block_on(run(&path));
            // Don't wait for blocking work that is still running, such as
            // diffing a huge commit. Dropping the runtime would.
            rt.shutdown_background();
            r
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("tergi: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(path: &Path) -> Result<()> {
    let repo = Repo::open(path).await?;
    let resume = Reporter::from_env(&repo.workdir);
    let report = || {
        if let Some(r) = &resume {
            terminal::write_raw(&r.report());
        }
    };
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let mut winch = signal(SignalKind::window_change())?;
    terminal::install_panic_hook();
    let mut term = terminal::setup().context("could not set up the terminal")?;
    let mut input = match Reader::start() {
        Ok(input) => input,
        Err(e) => {
            terminal::restore();
            return Err(anyhow::Error::from(e).context("could not read from the terminal"));
        }
    };
    let mut app = App::new(repo, cfg, config_error);
    app.config_path = config_path;
    app.store = Store::default_path().map(|p| Store::new(p, &app.repo.common_dir));

    let result = async {
        // Draw the first frame in the terminal's colors, if it answers in
        // time.
        input.ask(true);
        if let Some(a) = input.wait_for_answers(ANSWER_WAIT).await? {
            answered(&mut app, &mut input, &a)?;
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
            term.draw(|f| tergi::ui::draw::draw(&mut app, f))?;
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
                    answered(&mut app, &mut input, &a)?;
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

/// How long to wait for the terminal's colors before drawing. Answers
/// that come later are used when they come.
const ANSWER_WAIT: Duration = Duration::from_millis(500);

/// What the main loop waits for.
enum Next {
    App(Option<AppEvent>),
    Terminal(Input),
    Resize,
}

/// Handle what the terminal sent.
fn take(app: &mut App, input: &mut Reader, i: Input) -> Result<()> {
    match i {
        Input::Event(e) => {
            // Rex tells us when its theme switches between dark and light,
            // but not when it changes to another dark one. The user may
            // have changed it while away.
            if e == Event::FocusGained {
                input.ask(false);
            }
            app.handle(AppEvent::Input(e));
        }
        Input::Scheme(_) => input.ask(false),
        Input::Answers(a) => answered(app, input, &a)?,
    }
    Ok(())
}

/// Use the answers to a query.
fn answered(app: &mut App, input: &mut Reader, answers: &Answers) -> Result<()> {
    if input.answered() && answers.keyboard {
        terminal::enhance_keyboard()?;
    }
    app.set_terminal_colors(answers.colors);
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
        .env_remove(tergi::resume::TOKEN)
        .status()
        .await
        .context("could not start the editor")?;
    if !status.success() {
        anyhow::bail!("the editor exited with {status}");
    }
    Ok(())
}
