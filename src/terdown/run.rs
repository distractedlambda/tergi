//! terdown's command line and main loop.

use std::ffi::OsString;
use std::io::{IsTerminal as _, Read as _, Write as _};
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::{Context as _, Result, bail};
use clap::Parser;
use notify::RecommendedWatcher;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use super::find::{self, Found};
use super::link::{self, Target};
use super::tree::Tree;
use super::{How, Request, Shown, Viewer};
use crate::config::{self, Config};
use crate::resume::Reporter;
use crate::rex::{self, Rex, Side};
use crate::terminal::session::Session;
use crate::terminal::{self, Mouse, Took};
use crate::theme::Theme;
use crate::tool::{self, Launch};
use crate::ui::{edge, markdown};

/// Read Markdown in the terminal.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The file to read, or a folder to pick files from. `-` reads
    /// standard input. Without a path, terdown shows the current folder,
    /// or reads standard input when that isn't a terminal.
    path: Option<PathBuf>,
    /// Start at the heading that ANCHOR names, as the part of a link
    /// after `#` does.
    #[arg(long, value_name = "ANCHOR")]
    anchor: Option<String>,
}

/// Where the document comes from.
enum Source {
    File(PathBuf),
    /// A folder, to pick documents from.
    Folder(PathBuf),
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
    /// The file changed, and this is what it holds now, or why it
    /// couldn't be read. The number says which time `Watched` started
    /// watching, since the viewer may show another file by now.
    File(u64, std::io::Result<Vec<u8>>),
    Config(Result<Config, String>),
    /// Some of the files in the folder.
    Found(Found),
    /// Every file in the folder was found.
    Listed,
    /// Files may have come or gone in the folder.
    FolderChanged,
    /// What went wrong when `rex` was asked to open a link.
    Failed(String),
    /// A drag that's held at an edge scrolls again.
    Drag,
}

/// The file's bytes as text. Markdown is text, but a file that isn't
/// UTF-8 should still show what it can. A byte order mark at the start,
/// as some Windows editors write, isn't part of the text, and would keep
/// the first line from being a heading or the start of front matter.
fn text(bytes: Vec<u8>) -> String {
    let mut text = String::from_utf8(bytes)
        .unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned());
    if text.starts_with('\u{feff}') {
        text.remove(0);
    }
    text
}

async fn run(launch: &Launch, cli: Cli) -> Result<()> {
    let source = match cli.path {
        Some(p) if p.as_os_str() == "-" => Source::Stdin,
        Some(p) if p.is_dir() => Source::Folder(p),
        Some(p) => Source::File(p),
        None if !std::io::stdin().is_terminal() => Source::Stdin,
        None => Source::Folder(".".into()),
    };
    // The document's name and what it holds, unless it's still to be
    // picked.
    let document = match &source {
        Source::File(p) => {
            let bytes =
                std::fs::read(p).with_context(|| format!("could not read {}", p.display()))?;
            Some((p.display().to_string(), bytes))
        }
        Source::Folder(p) => {
            if cli.anchor.is_some() {
                bail!("--anchor needs a file, and {} is a folder", p.display());
            }
            // So that a folder that can't be read doesn't look empty.
            std::fs::read_dir(p).with_context(|| format!("could not read {}", p.display()))?;
            None
        }
        Source::Stdin => {
            let mut bytes = Vec::new();
            std::io::stdin()
                .read_to_end(&mut bytes)
                .context("could not read standard input")?;
            Some(("standard input".to_owned(), bytes))
        }
    };
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let printing = !std::io::stdout().is_terminal();
    let mut viewer = match (&source, document) {
        (Source::Folder(p), _) if printing => return print_files(p).await,
        (_, Some((_, bytes))) if printing => return print(&text(bytes), &cfg),
        (_, Some((name, bytes))) => Viewer::new(name, text(bytes), cfg),
        (Source::Folder(p) | Source::File(p), None) => Viewer::browse(p, cfg),
        (Source::Stdin, None) => bail!("could not read standard input"),
    };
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
    let to_loop = tx.clone();
    let _watcher = config::follow(config_path.as_deref(), move |c| {
        let _ = to_loop.send(Next::Config(c));
    });

    // The folders to watch, as they are found.
    let (folders, to_watch) = unbounded_channel::<Vec<PathBuf>>();
    if viewer.tree.is_some() {
        let to_loop = tx.clone();
        match find::watch(to_watch, move || {
            let _ = to_loop.send(Next::FolderChanged);
        }) {
            Ok(run) => {
                tokio::spawn(run);
            }
            Err(e) => {
                viewer.message = Some((format!("New files won't show: {e:#}"), true));
            }
        }
    }

    // terdown takes the mouse to follow links, and selects text itself.
    let mut session = Session::start(Mouse::Capture)?;
    let mut watched = Watched::default();
    let rex = Rex::from_env();
    // Draw the first frame in the terminal's colors, if it answers in time.
    let colors = session.colors().await?;
    take(&mut viewer, colors);
    watched.update(&mut viewer, &mut session, launch, &tx);
    loop {
        // A link, the tree or going back may have shown something else.
        if watched.shown.as_ref() != Some(&viewer.shown()) {
            watched.update(&mut viewer, &mut session, launch, &tx);
        }
        if let Some(t) = &mut viewer.tree
            && t.start_listing()
        {
            let (root, tx) = (t.root.clone(), tx.clone());
            tokio::spawn(async move {
                let to_loop = tx.clone();
                find::find(&root, move |f| {
                    let _ = to_loop.send(Next::Found(f));
                })
                .await;
                let _ = tx.send(Next::Listed);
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
                    take(&mut viewer, took);
                }
            }
            Next::Drag => viewer.drag_on(Instant::now()),
            // The viewer showed another file since this one changed.
            Next::File(g, _) if g != watched.generation => {}
            Next::File(_, Ok(bytes)) => viewer.set_text(text(bytes)),
            Next::File(_, Err(e)) => {
                viewer.message = Some((format!("Couldn't read the file again: {e}"), true));
            }
            Next::Found(f) => {
                if let Some(t) = &mut viewer.tree {
                    t.found(f);
                }
            }
            Next::Listed => {
                if let Some(t) = &mut viewer.tree {
                    t.listed();
                    let _ = folders.send(t.folders());
                }
            }
            Next::FolderChanged => {
                if let Some(t) = &mut viewer.tree {
                    t.list();
                }
            }
            Next::Config(Ok(cfg)) => viewer.set_config(cfg),
            Next::Config(Err(e)) | Next::Failed(e) => viewer.message = Some((e, true)),
        }
        if viewer.quit {
            session.quit();
            return Ok(());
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
            let colors = session.suspend().await?;
            take(&mut viewer, colors);
        }
    }
}

/// Handle what the terminal sent. A new size needs nothing, since each
/// frame lays the document out for the size there is.
fn take(viewer: &mut Viewer, took: Took) {
    match took {
        Took::Event(e) => viewer.handle(&e),
        Took::Colors(c) => viewer.set_terminal_colors(c),
        Took::Nothing => {}
    }
}

/// What the viewer shows, whose file is watched for changes.
#[derive(Default)]
struct Watched {
    shown: Option<Shown>,
    watcher: Option<RecommendedWatcher>,
    /// How many times this started watching a file. Changes reported for
    /// an earlier one are no longer of the file shown.
    generation: u64,
}

impl Watched {
    /// Watch the file that `viewer` shows now, and report the command
    /// that opens it, or the folder whose tree it shows, again.
    fn update(
        &mut self,
        viewer: &mut Viewer,
        session: &mut Session,
        launch: &Launch,
        tx: &UnboundedSender<Next>,
    ) {
        let shown = viewer.shown();
        self.generation += 1;
        self.watcher = None;
        if let Shown::File(p) = &shown {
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
        // path is a full one. Standard input can't come back.
        let full = match &shown {
            Shown::File(p) | Shown::Folder(p) => {
                Some(std::path::absolute(p).unwrap_or_else(|_| p.clone()))
            }
            Shown::Stdin => None,
        };
        let command = full.as_ref().map(|p| launch.command(&[p.as_os_str()]));
        session.set_resume(Reporter::from_env(command.as_deref()));
        self.shown = Some(shown);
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
    let lines = doc.lines.iter().map(ToString::to_string);
    print_lines(lines.map(|l| l.trim_end().as_bytes().to_vec()))
}

/// Write the paths of the Markdown files in the folder `root` to standard
/// output, for when it isn't a terminal.
async fn print_files(root: &Path) -> Result<()> {
    let mut tree = Tree::new(root);
    let (tx, mut rx) = unbounded_channel();
    find::find(root, move |f| {
        let _ = tx.send(f);
    })
    .await;
    while let Some(f) = rx.recv().await {
        tree.found(f);
    }
    let files = tree.in_order().into_iter();
    print_lines(files.map(|p| p.into_os_string().into_vec()))
}

fn print_lines(lines: impl Iterator<Item = Vec<u8>>) -> Result<()> {
    let mut out = std::io::stdout().lock();
    for mut line in lines {
        line.push(b'\n');
        match out.write_all(&line) {
            // Whatever reads it, such as `head`, has all it wanted.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
            r => r.context("could not write to standard output")?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_has_no_byte_order_mark() {
        assert_eq!(text(b"\xef\xbb\xbf# Title\n".to_vec()), "# Title\n");
        assert_eq!(text(b"\xef\xbb\xbf# \xff\n".to_vec()), "# \u{fffd}\n");
        assert_eq!(text(b"\xef\xbb\xbf".to_vec()), "");
        // Only one at the very start is a mark.
        assert_eq!(text("a\u{feff}b".into()), "a\u{feff}b");
    }
}
