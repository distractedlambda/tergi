use std::ffi::OsString;
use std::path::Path;
use std::process::ExitCode;

use tergi::tool::{self, Choice, Tool};

fn main() -> ExitCode {
    // Arguments and the socket path can be paths that aren't UTF-8, so
    // they are read as they are. `std::env::args` would panic on them.
    let args: Vec<OsString> = std::env::args_os().collect();
    // Modes used when git calls back into tergi. Git runs the executable
    // by its own path, whatever name started it.
    if args.get(1).is_some_and(|a| a == "__seq-editor") && args.len() >= 4 {
        return match tergi::git::rebase::seq_editor_main(Path::new(&args[2]), Path::new(&args[3])) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("tergi: {e:#}");
                ExitCode::FAILURE
            }
        };
    }
    match tool::choose(args) {
        Choice::Tool(launch, args) => match launch.tool {
            Tool::Tergi => tergi::app::run::main(&launch, args),
            Tool::Terdown => tergi::terdown::run::main(&launch, args),
            Tool::Terdiff => tergi::terdiff::run::main(&launch, args),
            Tool::Tess => tergi::tess::run::main(&launch, args),
        },
        Choice::Terkit(args) => tool::terkit_main(args),
    }
}
