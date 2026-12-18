//! Explicit, local-only check of the Windows render endpoint. Never saves
//! audio, opens a microphone, starts the agent or changes any default.
#[cfg(windows)]
fn main() -> anyhow::Result<()> {
    use link_audio::desktop::{self, Event};
    use std::{
        thread,
        time::{Duration, Instant},
    };
    anyhow::ensure!(
        std::env::args().nth(1).as_deref() == Some("--levels-only"),
        "Run with --levels-only while a Windows app is playing sound"
    );
    let mut capture = desktop::start(false)?;
    let start = Instant::now();
    let mut ready = false;
    let mut blocks = 0;
    let mut active = 0;
    let mut gaps = 0;
    let mut peak = 0u16;
    while start.elapsed() < Duration::from_secs(8) {
        match capture.events.try_recv() {
            Ok(Event::Ready) => {
                ready = true;
                println!("Opened the Windows playback mix. Checking levels only.");
            }
            Ok(Event::Samples { pcm, gap, .. }) => {
                let max = pcm
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|b| i16::from_le_bytes(*b).unsigned_abs())
                    .max()
                    .unwrap_or(0);
                if blocks > 0 && gap {
                    gaps += 1;
                }
                blocks += 1;
                active += usize::from(max > 32);
                peak = peak.max(max);
            }
            Err(tokio::sync::mpsc::error::TryRecvError::Empty) => {
                thread::sleep(Duration::from_millis(4))
            }
            Ok(Event::Failed) | Err(tokio::sync::mpsc::error::TryRecvError::Disconnected) => {
                anyhow::bail!(
                    "Playback capture stopped after {blocks} blocks (opened = {ready}). Check the active Windows output."
                );
            }
        }
    }
    drop(capture);
    println!(
        "8 s, {blocks} stereo blocks, {active} with signal, {gaps} gap flags, peak {peak} of 32768."
    );
    anyhow::ensure!(ready, "The default Windows output did not open.");
    anyhow::ensure!(
        active > 0,
        "No audible samples. Play a known sound through the default Windows output and check the app mixer."
    );
    Ok(())
}

#[cfg(not(windows))]
fn main() {
    println!("Run this playback check on the Windows sender.");
}
