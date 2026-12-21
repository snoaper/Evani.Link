//! Run only on a disposable hosted Mac. Exercise the shipping AppKit bridge,
//! release on the desktop itself and on the target, then verify every byte.
//! This fixture sends no mouse events.
#[cfg(not(target_os = "macos"))]
fn main() {}

#[cfg(target_os = "macos")]
fn main() {
    use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
    use link_input::{
        drag::{self, DragToken, DropEvent, DropStart, FileDrag, Pipe},
        platform::{mac_drag, macos},
        proto::DragOutcome,
    };
    use std::{
        env, fs,
        path::PathBuf,
        sync::{Arc, mpsc},
        thread,
        time::{Duration, Instant},
    };

    assert_eq!(env::var("GITHUB_ACTIONS").as_deref(), Ok("true"));
    assert_eq!(
        env::var("RUNNER_ENVIRONMENT").as_deref(),
        Ok("github-hosted")
    );
    let desktop = PathBuf::from(env::var_os("HOME").unwrap()).join("Desktop");
    assert!(desktop.is_dir());
    let displays = macos::screens();
    let main = displays.monitors[displays.main_index()].rect;
    let task = thread::spawn(move || {
        for (label, target, pause) in [
            (
                "bare desktop",
                (main.x + main.w / 3, main.y + main.h / 2),
                1400,
            ),
            (
                "opposite side",
                (main.x + main.w - 96, main.y + main.h * 2 / 3),
                15,
            ),
            ("Desktop target", (main.x + main.w / 2, main.y + 64), 100),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let unique = temp.path().file_name().unwrap().to_string_lossy();
            let name = format!("evani-receiver-{unique}.bin");
            let file = temp.path().join(&name);
            let dest = desktop.join(&name);
            assert!(!dest.try_exists().unwrap());
            let bytes: Vec<u8> = (0..38646).map(|v| (v % 251) as u8).collect();
            fs::write(&file, &bytes).unwrap();
            let (mut list, _) = drag::build_list(1, &[file]).unwrap();
            list.icon_png =
                Some(link_input::platform::encode_png(96, 96, &vec![215; 96 * 96 * 4]).unwrap());
            let token = DragToken::new();
            let (tx, rx) = mpsc::channel();
            let copy = bytes.clone();
            let release = token.clone();
            mac_drag::MacDrag
                .start(DropStart {
                    list,
                    token: token.clone(),
                    events: Arc::new(move |event| tx.send(event).unwrap()),
                    downloads: None,
                    open: Arc::new(move |index, offset| {
                        assert!(release.dropped());
                        assert_eq!((index, offset), (0, 0));
                        let pipe = Pipe::new(copy.len() as u64, drag::READ_AHEAD);
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .build()
                            .unwrap();
                        rt.block_on(pipe.push(&copy)).unwrap();
                        pipe.finish(Ok(()));
                        pipe
                    }),
                })
                .unwrap();
            let next = || {
                rx.recv_timeout(Duration::from_secs(8))
                    .expect("native receiver did not respond")
            };
            assert_eq!(next(), DropEvent::Pressed);
            thread::sleep(Duration::from_millis(pause));
            assert!(token.dragging() && !token.cancelled() && !token.dropped());
            assert!(!dest.exists());
            assert!(token.release_at(target));
            assert_eq!(next(), DropEvent::Dropped);
            assert_eq!(
                next(),
                DropEvent::Ended(DragOutcome::Copied {
                    files: 1,
                    bytes: 38646
                })
            );
            assert_eq!(fs::read(&dest).unwrap(), bytes);
            fs::remove_file(dest).unwrap();
            println!(
                "Mac receiver copied 38646 bytes at {label} after {pause} ms. All bytes match."
            );
        }
    });
    let until = Instant::now() + Duration::from_secs(32);
    while !task.is_finished() {
        assert!(Instant::now() < until, "Mac preview worker timed out");
        if !mac_drag::pump() {
            // SAFETY: same main-thread Core Foundation mode used by the agent.
            CFRunLoop::run_in_mode(
                unsafe { kCFRunLoopDefaultMode },
                Duration::from_millis(100),
                false,
            );
        }
    }
    task.join().unwrap();
}
