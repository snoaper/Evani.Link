//! `evani-link-agent`: the Evani.Link background agent (BUILD-PLAN M3). Everything
//! lives in the library; this only reads the command line and runs it.

// No console window on Windows (BUILD-PLAN M3 "Windows GUI-subsystem binary").
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::{io::Write, process::ExitCode};

use link_agent::{
    AgentOptions, args,
    product::{ProductHooks, ProductOptions},
};

fn main() -> ExitCode {
    let parsed = args::parse(std::env::args_os().skip(1));
    let wants_console = match &parsed {
        Ok(a) => a.foreground || a.help || a.version,
        Err(_) => true,
    };
    if wants_console {
        link_agent::attach_parent_console();
    }
    let a = match parsed {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(std::io::stderr(), "{e}");
            return ExitCode::from(2);
        }
    };
    if a.help {
        let _ = write!(std::io::stdout(), "{}", args::USAGE);
        return ExitCode::SUCCESS;
    }
    if a.version {
        let _ = writeln!(
            std::io::stdout(),
            "evani-link-agent {}",
            link_agent::VERSION
        );
        return ExitCode::SUCCESS;
    }
    let exit = link_agent::run(
        AgentOptions::from(&a),
        ProductHooks::new(ProductOptions::from_env()),
    );
    if let Some(m) = exit.message() {
        let _ = writeln!(std::io::stderr(), "{m}");
    }
    ExitCode::from(exit.code())
}
