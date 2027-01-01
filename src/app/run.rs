//! tergi's main loop.

use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Parser;

use crate::app::{App, AppEvent, REFRESH_ALL, Repo, Suspend};
use crate::config::Config;
use crate::exe::Running;
use crate::program_status::Status;
use crate::resume::Reporter;
use crate::state::Store;
use crate::terminal::session::Session;
use crate::terminal::{self, Mouse, Took};
use crate::tool::{self, Launch};
use crate::ui::edge;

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
    let running = Running::current().ok();
    let repo = Repo::open(path).await?;
    let resume = Reporter::from_env(Some(&launch.command(&[repo.workdir.as_os_str()])));
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let mut app = App::new(repo, cfg, config_error);
    app.config_path = config_path;
    app.running = running;
    app.store = Store::default_path().map(|p| Store::new(p, &app.repo.common_dir));
    serve(app, resume).await
}

/// Run `app` in the terminal until the user quits. This is tergi's main
/// loop, and terdiff's, which is the same App without a repository.
/// `resume` tells the terminal how to start the tool again, if it can.
pub async fn serve(mut app: App, resume: Option<Reporter>) -> Result<()> {
    let mut session = Session::start(Mouse::Capture)?;
    let result = work(&mut app, &mut session, resume).await;
    if app.quit {
        session.quit();
    } else {
        drop(session);
    }
    app.finish_saving().await;
    result
}

/// The main loop itself, until the user quits.
async fn work(app: &mut App, session: &mut Session, resume: Option<Reporter>) -> Result<()> {
    // Draw the first frame in the terminal's colors, if it answers in time.
    let colors = session.colors().await?;
    take(app, colors);
    app.start();
    session.set_resume(resume);
    let mut cursor_mode = None;
    // The status the terminal last heard. Before the first report, the
    // terminal has none from us, which is as good as idle.
    let mut status = Status::default();
    loop {
        session.draw(|f| crate::ui::draw::draw(app, f))?;
        session.show(app.title(), app.pointer_shape());
        let mode = app.cursor_mode();
        if mode != cursor_mode {
            terminal::set_cursor_shape(mode);
            cursor_mode = mode;
        }
        let s = app.program_status();
        if s != status {
            terminal::write_raw(&s.report());
            status = s;
        }

        let drag_due = app.drag_due();
        tokio::select! {
            ev = app.next() => match ev {
                Some(ev) => app.handle(ev),
                None => break,
            },
            took = session.next() => {
                for took in session.burst(took?)? {
                    take(app, took);
                }
            }
            () = edge::wait(drag_due) => app.drag_on(Instant::now()),
        }
        // Handle what piled up in the background too before drawing again,
        // so a burst of events doesn't cause a burst of redraws.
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
            let (r, colors) = match s {
                Suspend::Stop => (Ok(()), session.suspend().await?),
                Suspend::Edit(file) => session.away(edit(&app.repo, &file)).await?,
            };
            take(app, colors);
            cursor_mode = None;
            // The terminal dropped a working or blocked status when
            // another program took the foreground, so that goes out again.
            status = Status::default();
            if let Err(e) = r {
                app.show_error("Couldn't run the editor", &e);
            }
            app.refresh(REFRESH_ALL);
        }
    }
    Ok(())
}

/// Handle what the terminal sent.
fn take(app: &mut App, took: Took) {
    match took {
        Took::Event(e) => app.handle(AppEvent::Input(e)),
        Took::Colors(c) => app.set_terminal_colors(c),
        Took::Nothing => {}
    }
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
