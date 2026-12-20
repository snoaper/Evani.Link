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
            "evani-link-agent {}{}",
            link_agent::VERSION,
            if cfg!(feature = "isolated-desktop-test") {
                " (isolated desktop test)"
            } else {
                ""
            }
        );
        return ExitCode::SUCCESS;
    }
    let opts = AgentOptions::from(&a);
    let hooks = ProductHooks::new(ProductOptions::from_env());
    #[cfg(target_os = "macos")]
    let exit = run_with_mac_events(opts, hooks);
    #[cfg(not(target_os = "macos"))]
    let exit = link_agent::run(opts, hooks);
    if let Some(m) = exit.message() {
        let _ = writeln!(std::io::stderr(), "{m}");
    }
    ExitCode::from(exit.code())
}

// A menu bar app and its agent have separate main threads. Blocking the
// agent's main thread on Tokio can leave macOS permission changes and media
// callbacks queued even after the owner approved the app in Settings.
#[cfg(target_os = "macos")]
fn run_with_mac_events(opts: AgentOptions, hooks: ProductHooks) -> link_agent::AgentExit {
    use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode};
    use link_agent::AgentExit;
    use std::{thread, time::Duration};

    let worker = thread::Builder::new()
        .name("evani-agent-runtime".into())
        .spawn(move || {
            // The real executable in the isolated integration tests must service
            // main-queue work, without opening a device or asking for permission.
            #[cfg(feature = "isolated-desktop-test")]
            {
                let (tx, rx) = std::sync::mpsc::channel();
                dispatch2::DispatchQueue::main().exec_async(move || {
                    let _ = tx.send(objc2::MainThreadMarker::new().is_some());
                });
                assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(true));
            }
            let exit = link_agent::run(opts, hooks);
            CFRunLoop::get_main().stop();
            exit
        });
    let worker = match worker {
        Ok(worker) => worker,
        Err(e) => return AgentExit::Failed(format!("Couldn’t start the agent runtime. {e}")),
    };
    // A finite timeout also covers a worker panic and a stop during startup.
    while !worker.is_finished() {
        // AppKit runs on this process's main thread only. Until the first
        // native drag window the existing Core Foundation pump is sufficient.
        if link_input::platform::mac_drag::pump() {
            continue;
        }
        let result = objc2::rc::autoreleasepool(|_| {
            // SAFETY: this is CoreFoundation's immutable default mode.
            CFRunLoop::run_in_mode(
                unsafe { kCFRunLoopDefaultMode },
                Duration::from_millis(500),
                false,
            )
        });
        if matches!(result, CFRunLoopRunResult::Finished) {
            thread::sleep(Duration::from_millis(50));
        }
    }
    worker
        .join()
        .unwrap_or_else(|_| AgentExit::Failed("The agent stopped unexpectedly.".into()))
}
