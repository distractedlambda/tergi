//! terdiff's command line. Its main loop is tergi's (`app::run::serve`).

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt as _;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use bstr::BString;
use clap::Parser;

use super::{Paths, read_stdin};
use crate::app::{App, Repo, Terdiff};
use crate::config::Config;
use crate::resume::Reporter;
use crate::tool::{self, Launch};

/// Compare two files or two folders in the terminal.
///
/// When one is a folder and the other a file, the file is compared with
/// the file of the same name in the folder. `/dev/null` stands for no
/// file, and `-` for standard input.
#[derive(Parser)]
#[command(version)]
struct Cli {
    /// The old file or folder.
    old: PathBuf,
    /// The new file or folder.
    new: PathBuf,
    /// Call the old side LABEL, and the new side the LABEL that comes
    /// second, in place of their paths, as `diff --label` does. A file's
    /// name picks its language.
    #[arg(
        short = 'L',
        long = "label",
        value_name = "LABEL",
        allow_hyphen_values = true
    )]
    labels: Vec<OsString>,
}

/// Run terdiff with the arguments after its name.
pub fn main(launch: &Launch, args: Vec<OsString>) -> ExitCode {
    let cli: Cli = tool::parse(launch, args);
    tool::run(launch.tool, run(launch, cli))
}

async fn run(launch: &Launch, cli: Cli) -> Result<()> {
    if cli.labels.len() > 2 {
        anyhow::bail!("give at most two labels, one for each side");
    }
    let labels: Vec<BString> = cli
        .labels
        .iter()
        .map(|l| BString::from(l.as_bytes()))
        .collect();
    let paths = Paths::new(&cli.old, &cli.new, &labels, read_stdin)?;
    // The same comparison, with the paths made absolute, since the
    // terminal may start it again in another folder.
    let files = paths.command();
    let mut args: Vec<&OsStr> = Vec::new();
    for l in &cli.labels {
        args.extend([OsStr::new("--label"), l.as_os_str()]);
    }
    args.extend(files.iter().flatten().map(|f| f.as_os_str()));
    let command = files.is_some().then(|| launch.command(&args));
    let resume = Reporter::from_env(command.as_deref());
    let config_path = Config::path();
    let (cfg, config_error) = config_path.as_deref().map(Config::load).unwrap_or_default();
    let here = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut app = App::new(Repo::folder(&here), cfg, config_error);
    app.config_path = config_path;
    app.terdiff = Some(Terdiff::new(paths));
    crate::app::run::serve(app, resume).await
}
