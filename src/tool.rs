//! The tools in terkit, and how it picks one.
//!
//! terkit is one executable with several tools in it, the way busybox
//! is. Under a tool's name, such as through a link named `tergi` that
//! points to it, it runs that tool. Under any other name, the first
//! argument names the tool, as in `terkit terdown README.md`.
//! `terkit --install` makes the links. `design/terkit.md` explains the
//! choices.

use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use clap::{CommandFactory as _, FromArgMatches as _, Parser};

/// What the executable is called.
pub const TERKIT: &str = "terkit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Tergi,
    Terdown,
    Terdiff,
    Tess,
}

impl Tool {
    pub const ALL: [Tool; 4] = [Tool::Tergi, Tool::Terdown, Tool::Terdiff, Tool::Tess];

    pub fn name(self) -> &'static str {
        match self {
            Tool::Tergi => "tergi",
            Tool::Terdown => "terdown",
            Tool::Terdiff => "terdiff",
            Tool::Tess => "tess",
        }
    }

    /// What the tool does, in a line, for terkit's help.
    pub fn about(self) -> &'static str {
        match self {
            Tool::Tergi => "Yet another terminal Git client",
            Tool::Terdown => "Read Markdown in the terminal",
            Tool::Terdiff => "Compare two files or folders in the terminal",
            Tool::Tess => "Page through text, with long lines scrolling sideways",
        }
    }

    pub fn named(name: &OsStr) -> Option<Tool> {
        Tool::ALL.into_iter().find(|t| name == t.name())
    }
}

/// How a tool was started, which it needs to tell the terminal how to
/// start it again (`resume`), and to name itself in its help.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub tool: Tool,
    /// The name the executable was started with, `argv[0]`.
    pub argv0: OsString,
    /// Whether the tool's name came as the first argument, as in
    /// `terkit tergi`, rather than as `argv[0]`.
    pub by_argument: bool,
}

impl Launch {
    /// The command that starts the tool the same way, with `args`.
    pub fn command<'a>(&'a self, args: &[&'a OsStr]) -> Vec<&'a OsStr> {
        let mut command = vec![self.argv0.as_os_str()];
        if self.by_argument {
            command.push(OsStr::new(self.tool.name()));
        }
        command.extend(args);
        command
    }

    /// How the tool's help names it: `tergi`, or `terkit tergi`.
    pub fn usage_name(&self) -> String {
        if self.by_argument {
            let program = Path::new(&self.argv0)
                .file_name()
                .map_or_else(|| TERKIT.into(), |n| n.to_string_lossy());
            format!("{program} {}", self.tool.name())
        } else {
            self.tool.name().to_owned()
        }
    }
}

/// What to run, from the command line.
#[derive(Debug, PartialEq, Eq)]
pub enum Choice {
    /// A tool, with the arguments after its name.
    Tool(Launch, Vec<OsString>),
    /// terkit itself, with the arguments after `argv[0]`.
    Terkit(Vec<OsString>),
}

/// Pick the tool that `args`, the whole command line, asks for.
pub fn choose(mut args: Vec<OsString>) -> Choice {
    let argv0 = if args.is_empty() {
        OsString::new()
    } else {
        args.remove(0)
    };
    if let Some(tool) = Path::new(&argv0).file_name().and_then(Tool::named) {
        let launch = Launch {
            tool,
            argv0,
            by_argument: false,
        };
        return Choice::Tool(launch, args);
    }
    if let Some(tool) = args.first().and_then(|a| Tool::named(a)) {
        args.remove(0);
        let launch = Launch {
            tool,
            argv0,
            by_argument: true,
        };
        return Choice::Tool(launch, args);
    }
    Choice::Terkit(args)
}

/// Parse a tool's arguments with clap, under the name it was started
/// with. On an error, or for `--help` and `--version`, this prints and
/// exits as clap does.
pub fn parse<C: Parser>(launch: &Launch, args: Vec<OsString>) -> C {
    let mut cmd = C::command()
        .name(launch.tool.name())
        .bin_name(launch.usage_name());
    let all = std::iter::once(OsString::from(launch.tool.name())).chain(args);
    let matches = cmd
        .try_get_matches_from_mut(all)
        .unwrap_or_else(|e| e.exit());
    C::from_arg_matches(&matches).unwrap_or_else(|e| e.with_cmd(&cmd).exit())
}

/// Run `work` on a new Tokio runtime, and exit with what it gives. An
/// error is printed after the tool's name.
pub fn run(tool: Tool, work: impl Future<Output = Result<()>>) -> ExitCode {
    let result = tokio::runtime::Runtime::new()
        .context("could not start the async runtime")
        .and_then(|rt| {
            let r = rt.block_on(work);
            // Don't wait for blocking work that is still running, such as
            // diffing a huge commit. Dropping the runtime would.
            rt.shutdown_background();
            r
        });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{}: {e:#}", tool.name());
            ExitCode::FAILURE
        }
    }
}

/// A kit of terminal tools in one executable.
#[derive(Parser)]
#[command(
    name = TERKIT,
    version,
    override_usage = "terkit <TOOL> [ARGS]...\n       terkit --install [DIR]",
    arg_required_else_help = true
)]
struct Cli {
    /// Make a link to terkit in DIR for each tool, named after the tool.
    /// DIR defaults to the folder terkit is in.
    #[arg(long, value_name = "DIR", num_args = 0..=1, exclusive = true)]
    install: Option<Option<PathBuf>>,
    /// The tool to run. The tools have their own `--help`.
    #[arg(value_name = "TOOL", hide = true)]
    tool: Option<OsString>,
    #[arg(trailing_var_arg = true, allow_hyphen_values = true, hide = true)]
    args: Vec<OsString>,
}

/// terkit's own command line, without a tool: help, the version, or
/// `--install`.
pub fn terkit_main(args: Vec<OsString>) -> ExitCode {
    let width = Tool::ALL.iter().map(|t| t.name().len()).max().unwrap_or(0);
    let mut tools = String::new();
    for t in Tool::ALL {
        tools.push_str(&format!("  {:width$}  {}\n", t.name(), t.about()));
    }
    let mut cmd = Cli::command()
        .help_template(format!(
            "{{about-with-newline}}\n{{usage-heading}} {{usage}}\n\n\
             Tools:\n{tools}\nOptions:\n{{options}}{{after-help}}"
        ))
        .after_help(
            "Run a tool as `terkit <TOOL>`, or through a link to terkit named after it, \
             which `terkit --install` makes.",
        );
    let all = std::iter::once(OsString::from(TERKIT)).chain(args);
    let matches = cmd
        .try_get_matches_from_mut(all)
        .unwrap_or_else(|e| e.exit());
    let cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.with_cmd(&cmd).exit());
    if let Some(tool) = cli.tool {
        // A tool that exists ran instead.
        cmd.error(
            clap::error::ErrorKind::InvalidValue,
            format!("there's no tool called '{}'", tool.to_string_lossy()),
        )
        .exit();
    }
    let Some(dir) = cli.install else {
        return ExitCode::SUCCESS;
    };
    match install(dir.as_deref()) {
        Ok(links) => {
            for link in links {
                println!("{}", link.display());
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{TERKIT}: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Make a link named after each tool in `dir`, or in terkit's own folder,
/// that points to this executable, and return the links. A link that is
/// there already is replaced, but any other file is left alone.
fn install(dir: Option<&Path>) -> Result<Vec<PathBuf>> {
    let exe = std::env::current_exe().context("could not find terkit's own path")?;
    // macOS gives the path that started us, which can be a link.
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let home = exe.parent().context("terkit's path has no folder")?;
    let dir = dir.unwrap_or(home);
    // A link next to terkit names it by its name only, so the two can move
    // together, as a package manager's folders do.
    let same = std::fs::canonicalize(dir).is_ok_and(|d| d == home);
    let target = match exe.file_name() {
        Some(name) if same => PathBuf::from(name),
        _ => exe.clone(),
    };
    let mut links = Vec::new();
    for tool in Tool::ALL {
        let link = dir.join(tool.name());
        link_to(&target, &link)?;
        links.push(link);
    }
    Ok(links)
}

/// Make `link` a symbolic link to `target`, replacing a link that is
/// there in one step.
fn link_to(target: &Path, link: &Path) -> Result<()> {
    match std::fs::symlink_metadata(link) {
        Ok(m) if m.file_type().is_symlink() => {
            if std::fs::read_link(link).is_ok_and(|t| t == target) {
                return Ok(());
            }
            let mut name = OsString::from(".");
            name.push(link.file_name().unwrap_or_default());
            name.push(format!(".{}.tmp", std::process::id()));
            let tmp = link.with_file_name(name);
            let _ = std::fs::remove_file(&tmp);
            std::os::unix::fs::symlink(target, &tmp)
                .and_then(|()| std::fs::rename(&tmp, link))
                .with_context(|| format!("could not replace {}", link.display()))
        }
        Ok(_) => bail!(
            "{} is already there and isn't a link, so it was left alone",
            link.display()
        ),
        Err(e) if e.kind() == ErrorKind::NotFound => std::os::unix::fs::symlink(target, link)
            .with_context(|| format!("could not make {}", link.display())),
        Err(e) => Err(e).with_context(|| format!("could not look at {}", link.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    fn launch(tool: Tool, argv0: &str, by_argument: bool) -> Launch {
        Launch {
            tool,
            argv0: argv0.into(),
            by_argument,
        }
    }

    #[test]
    fn picks_the_tool_by_name_then_by_argument() {
        assert_eq!(
            choose(args(&["tergi", "repo"])),
            Choice::Tool(launch(Tool::Tergi, "tergi", false), args(&["repo"]))
        );
        assert_eq!(
            choose(args(&["/usr/bin/terdown", "-"])),
            Choice::Tool(
                launch(Tool::Terdown, "/usr/bin/terdown", false),
                args(&["-"])
            )
        );
        assert_eq!(
            choose(args(&["terdiff", "a", "b"])),
            Choice::Tool(launch(Tool::Terdiff, "terdiff", false), args(&["a", "b"]))
        );
        assert_eq!(
            choose(args(&["terkit", "tess", "-l", "rs"])),
            Choice::Tool(launch(Tool::Tess, "terkit", true), args(&["-l", "rs"]))
        );
        // Under its own name, a tool takes any argument as its own, even
        // the name of another tool.
        assert_eq!(
            choose(args(&["tergi", "terdown"])),
            Choice::Tool(launch(Tool::Tergi, "tergi", false), args(&["terdown"]))
        );
        assert_eq!(
            choose(args(&["./terkit", "terdown", "a.md", "--help"])),
            Choice::Tool(
                launch(Tool::Terdown, "./terkit", true),
                args(&["a.md", "--help"])
            )
        );
        // Any other name works as terkit's.
        assert_eq!(
            choose(args(&["tk", "tergi"])),
            Choice::Tool(launch(Tool::Tergi, "tk", true), Vec::new())
        );
        assert_eq!(
            choose(args(&["terkit", "--install"])),
            Choice::Terkit(args(&["--install"]))
        );
        assert_eq!(
            choose(args(&["terkit", "Tergi"])),
            Choice::Terkit(args(&["Tergi"]))
        );
        assert_eq!(choose(args(&["tergi-dev"])), Choice::Terkit(Vec::new()));
        assert_eq!(choose(Vec::new()), Choice::Terkit(Vec::new()));
    }

    #[test]
    fn commands_start_the_tool_the_same_way() {
        let path = OsStr::new("/home/user/repo");
        let by_name = launch(Tool::Tergi, "tergi", false);
        assert_eq!(by_name.command(&[path]), ["tergi", "/home/user/repo"]);
        assert_eq!(by_name.usage_name(), "tergi");
        let by_argument = launch(Tool::Terdown, "/opt/bin/terkit", true);
        assert_eq!(
            by_argument.command(&[path]),
            ["/opt/bin/terkit", "terdown", "/home/user/repo"]
        );
        assert_eq!(by_argument.usage_name(), "terkit terdown");
    }

    #[test]
    fn links_replace_only_links() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("tergi");
        link_to(Path::new("terkit"), &link).unwrap();
        assert_eq!(std::fs::read_link(&link).unwrap(), Path::new("terkit"));
        link_to(Path::new("terkit"), &link).unwrap();
        link_to(Path::new("/elsewhere/terkit"), &link).unwrap();
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("/elsewhere/terkit")
        );
        let file = dir.path().join("terdown");
        std::fs::write(&file, "mine").unwrap();
        let e = link_to(Path::new("terkit"), &file).unwrap_err();
        assert!(e.to_string().contains("isn't a link"), "{e}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "mine");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2, "no temporary links are left: {names:?}");
    }
}
