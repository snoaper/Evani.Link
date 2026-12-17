//! `evani-link`: Evani.Link's command line.
//!
//! - Agent commands talk to the background agent through the local control API
//!   (BUILD-PLAN M4): `status`, `peers`, `pair`, `join`, `open`, `jobs`, `send-job`,
//!   `settings`, `stats`, `log`, and `agent install | uninstall | status` (M3).
//! - `diag ...` runs the spike's connection test (protocol 1), unchanged
//!   (BUILD-PLAN M1).

use std::{path::PathBuf, process::ExitCode};

mod agent_cmds;
mod diag;

const HELP: &str = "\
Evani.Link links your own computers directly, so one can run jobs for another.

USAGE
  evani-link diag <command> [options]   The connection test: pair, join, listen, connect,
                                         devices, forget, settings, firewall. Run
                                         `evani-link diag help` for all of it.
  evani-link help                       This text.

";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--config-dir <folder>` before the command: another settings folder (tests).
    let mut config_dir: Option<PathBuf> = None;
    if args.first().map(String::as_str) == Some("--config-dir") {
        if args.len() < 2 {
            eprintln!("--config-dir needs a folder.");
            return ExitCode::from(2);
        }
        config_dir = Some(PathBuf::from(args.remove(1)));
        args.remove(0);
    }
    match args.first().map(String::as_str) {
        Some("diag") => {
            args.remove(0);
            diag::main(args)
        }
        None | Some("help" | "--help" | "-h") => {
            print!("{HELP}{}", agent_cmds::HELP);
            ExitCode::SUCCESS
        }
        Some("--version" | "-V" | "version") => {
            println!("evani-link {}", link_api::build::full());
            ExitCode::SUCCESS
        }
        Some(_) => agent_cmds::main(config_dir, args),
    }
}
