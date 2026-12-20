//! terdown's command line and main loop.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use notify::RecommendedWatcher;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::link::{self, Target};
use super::{How, Request, Viewer};
use crate::config::{self, Config};
use crate::resume::Reporter;
use crate::rex::{self, Rex, Side};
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
    /// Start at the heading that ANCHOR names, as the part of a link
    /// after `#` does.
    #[arg(long, value_name = "ANCHOR")]
    anchor: Option<String>,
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
    /// couldn't be read. The number says which time `Shown` started
    /// watching, since the viewer may show another file by now.
    File(u64, std::io::Result<Vec<u8>>),
    Config(Result<Config, String>),
    /// What went wrong when `rex` was asked to open a link.
    Failed(String),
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

    let mut viewer = Viewer::new(name, text(bytes), cfg);
    if let Source::File(p) = &source {
        viewer.path = Some(link::normalize(p));
    }
    if let Some(a) = cli.anchor {
        viewer.start_at(a);
    }
    if let Some(e) = config_error {
        viewer.message = Some((e, true));
    }

    // Changes to the file and to the config come in on one channel.
    let (tx, mut changes) = unbounded_channel::<Next>();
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

    let mut winch = signal(SignalKind::window_change())?;
    terminal::install_panic_hook();
    // terdown takes the mouse to follow links, and selects text itself.
    let mut term = terminal::setup(Mouse::Capture).context("could not set up the terminal")?;
    let mut input = match Reader::start() {
        Ok(input) => input,
        Err(e) => {
            terminal::restore();
            return Err(anyhow::Error::from(e).context("could not read from the terminal"));
        }
    };

    let mut shown = Shown::default();
    let rex = Rex::from_env();
    let result = async {
        // Draw the first frame in the terminal's colors, if it answers in
        // time.
        input.ask(true);
        if let Some(a) = input.wait_for_answers(ANSWER_WAIT).await? {
            viewer.set_terminal_colors(terminal::answered(&mut input, &a)?);
        }
        shown.update(&mut viewer, launch, &tx);
        let mut title = None;
        let mut pointer = "default";
        loop {
            // A link or going back may have shown another file.
            if viewer.path != shown.path {
                shown.update(&mut viewer, launch, &tx);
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
            match next {
                Next::Terminal(Took::Event(e)) => viewer.handle(&e),
                Next::Terminal(Took::Colors(c)) => viewer.set_terminal_colors(c),
                Next::Terminal(Took::Nothing) => {}
                // The next frame lays the document out for the new size.
                Next::Resize => {}
                // The viewer showed another file since this one changed.
                Next::File(g, _) if g != shown.generation => {}
                Next::File(_, Ok(bytes)) => viewer.set_text(text(bytes)),
                Next::File(_, Err(e)) => {
                    viewer.message = Some((format!("Couldn't read the file again: {e}"), true));
                }
                Next::Config(Ok(cfg)) => viewer.set_config(cfg),
                Next::Config(Err(e)) | Next::Failed(e) => viewer.message = Some((e, true)),
            }
            if viewer.quit {
                break;
            }
            if let Some(Request::Open(target, how)) = viewer.request.take() {
                let to = Opener {
                    launch,
                    rex: rex.as_ref(),
                    tx: &tx,
                };
                to.open(&mut viewer, target, how).await;
            }
            if std::mem::take(&mut viewer.reload) {
                match &viewer.path {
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
                shown.report();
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
        && let Some(r) = &shown.resume
    {
        terminal::write_raw(&r.clear());
    }
    input.stop();
    terminal::restore();
    drop(watchers);
    result
}

/// The file the viewer shows, which is watched for changes, and the
/// command that the terminal is told brings it back.
#[derive(Default)]
struct Shown {
    path: Option<PathBuf>,
    watcher: Option<RecommendedWatcher>,
    /// How many times this started watching a file. Changes reported for
    /// an earlier one are no longer of the file shown.
    generation: u64,
    resume: Option<Reporter>,
}

impl Shown {
    /// Watch the file that `viewer` shows now, and report the command
    /// that opens it again.
    fn update(&mut self, viewer: &mut Viewer, launch: &Launch, tx: &UnboundedSender<Next>) {
        self.path = viewer.path.clone();
        self.generation += 1;
        self.watcher = None;
        if let Some(p) = &self.path {
            let tx = tx.clone();
            let generation = self.generation;
            match config::watch_file(p, move |r| {
                let _ = tx.send(Next::File(generation, r));
            }) {
                Ok((w, run)) => {
                    self.watcher = Some(w);
                    tokio::spawn(run);
                }
                Err(e) => {
                    viewer.message = Some((format!("Changes to the file won't show: {e:#}"), true));
                }
            }
        }
        // The terminal may start the command again somewhere else, so the
        // file goes by its full path. Standard input can't come back.
        let full = self
            .path
            .as_ref()
            .map(|p| std::path::absolute(p).unwrap_or_else(|_| p.clone()));
        let command = full.as_ref().map(|p| launch.command(&[p.as_os_str()]));
        self.resume = Reporter::from_env(command.as_deref());
        self.report();
    }

    fn report(&self) {
        if let Some(r) = &self.resume {
            terminal::write_raw(&r.report());
        }
    }
}

/// What opens where links go.
struct Opener<'a> {
    launch: &'a Launch,
    /// The Rex pane terdown runs in, if it runs in Rex.
    rex: Option<&'a Rex>,
    /// Where failures of `rex` go, since it runs in the background.
    tx: &'a UnboundedSender<Next>,
}

impl Opener<'_> {
    /// Open where a link goes: a file in place of the document, or in
    /// Rex in a new pane, and in Rex an address on the computer that
    /// shows it.
    async fn open(&self, viewer: &mut Viewer, target: Target, how: How) {
        match target {
            Target::File {
                path,
                rooted,
                anchor,
            } => {
                let file = match link::locate(&path, rooted, &viewer.dir()) {
                    Ok(file) => file,
                    Err(e) => {
                        viewer.message = Some((e, true));
                        return;
                    }
                };
                // Outside Rex, there's only here.
                let side = match how {
                    How::Here => None,
                    How::Right => Some(Side::Right),
                    How::Below => Some(Side::Below),
                };
                if let (Some(rex), Some(side)) = (self.rex, side) {
                    let command = self.command(&file, anchor.as_deref());
                    let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
                    self.run(rex.split(side, &dir, &command));
                    return;
                }
                match tokio::fs::read(&file).await {
                    Ok(bytes) => {
                        let name = file.display().to_string();
                        viewer.show(Some(file), name, text(bytes), anchor);
                    }
                    Err(e) => {
                        viewer.message =
                            Some((format!("Couldn't read {}: {e}", file.display()), true));
                    }
                }
            }
            Target::Url(url) => match self.rex {
                Some(rex) => self.run(rex.open(&url)),
                None => viewer.message = Some((format!("Only Rex can open {url}"), true)),
            },
            // The viewer goes to headings in the document itself.
            Target::Anchor(_) => {}
        }
    }

    /// The command that runs terdown on `file` in another pane, at the
    /// heading that `anchor` names: this program, by a path that works
    /// from anywhere, as `launch` ran it, and the file by its full path.
    fn command(&self, file: &Path, anchor: Option<&str>) -> Vec<OsString> {
        let file = std::path::absolute(file).unwrap_or_else(|_| file.to_path_buf());
        let anchor = anchor.map(|a| OsString::from(format!("--anchor={a}")));
        let args: Vec<&std::ffi::OsStr> = anchor
            .iter()
            .map(OsString::as_os_str)
            .chain([file.as_os_str()])
            .collect();
        let mut command: Vec<OsString> = self
            .launch
            .command(&args)
            .into_iter()
            .map(ToOwned::to_owned)
            .collect();
        command[0] = rex::program(&self.launch.argv0).into_os_string();
        command
    }

    /// Run a `rex` command in the background, and show why if it fails.
    fn run(&self, cmd: tokio::process::Command) {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            if let Err(e) = rex::run(cmd).await {
                let _ = tx.send(Next::Failed(e));
            }
        });
    }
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
