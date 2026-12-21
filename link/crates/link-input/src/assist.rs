//! One action at a time on an attended, paired desktop. Shares the existing
//! input transport and OS guards. No remote shell or persistent input queue.
use super::*;
use link_proto::assist::{Action, MAX_FILE, MAX_TEXT, Point};

pub(super) struct Permit {
    peer: EndpointId,
    start: Instant,
    last: Option<Instant>,
    actions: u32,
}
const LIFE: Duration = Duration::from_secs(900);
fn ready(i: &Inner, who: &EndpointId) -> Result<(), String> {
    i.host.check(who, Use::Control).map_err(|(_, s)| s)?;
    if !i.cfg.read().unwrap_or_else(|e| e.into_inner()).enabled {
        return Err("Turn on keyboard and mouse sharing first.".into());
    }
    if !i.host.codex_screen() {
        return Err("Turn on Share this screen on the receiving computer.".into());
    }
    if let Some(reason) = i.sys.sink.blocked_now() {
        return Err(reason.sentence("This computer"));
    }
    if i.sys.sink.desk() != Desk::Normal {
        return Err("Access is suspended for this desktop.".into());
    }
    let s = i.status.borrow();
    if s.mode != Mode::Ready || s.problem.is_some() {
        return Err("Keyboard and mouse sharing is busy or unavailable.".into());
    }
    Ok(())
}
fn check(i: &Inner, peer: EndpointId) -> Result<(), String> {
    if !lock(&i.assist)
        .as_ref()
        .is_some_and(|p| p.peer == peer && p.start.elapsed() < LIFE)
    {
        return Err(
            "Open the Codex tab on the receiving computer and allow this computer for 15 minutes."
                .into(),
        );
    }
    if let Err(e) = ready(i, &peer) {
        lock(&i.assist).take();
        return Err(e);
    }
    Ok(())
}

impl InputService {
    pub fn revoke_codex(&self) {
        lock(&self.inner.assist).take();
    }
    pub(super) fn revoke_peer(&self, peer: EndpointId) {
        let mut a = lock(&self.inner.assist);
        if a.as_ref().is_some_and(|p| p.peer == peer) {
            a.take();
        }
    }
    pub fn grant_codex(&self, peer: EndpointId) -> Result<(), String> {
        ready(&self.inner, &peer)?;
        let mut a = lock(&self.inner.assist);
        if a.as_ref().is_some_and(|p| p.start.elapsed() < LIFE) {
            return Err("Stop the current Codex session before allowing another.".into());
        }
        *a = Some(Permit {
            peer,
            start: Instant::now(),
            last: None,
            actions: 0,
        });
        info!(
            "Codex control allowed for 15 minutes for {}.",
            peer.fmt_short()
        );
        Ok(())
    }
    pub fn codex_status(&self) -> Option<(EndpointId, u64, u32)> {
        let peer = lock(&self.inner.assist).as_ref()?.peer;
        check(&self.inner, peer).ok()?;
        let a = lock(&self.inner.assist);
        let a = a.as_ref()?;
        Some((
            a.peer,
            LIFE.saturating_sub(a.start.elapsed()).as_secs(),
            a.actions,
        ))
    }
    pub async fn codex_send(&self, peer: EndpointId, action: Action) -> Result<(), String> {
        let conn = self
            .inner
            .host
            .connection(&peer)
            .ok_or("The selected computer is not connected.")?;
        // Never replay an input after reconnect. The receiver only reads the
        // command after checking its own live grant for this connection.
        let call = async {
            let (mut send, mut recv) = conn.open_bi().await.map_err(|_| "No active link.")?;
            send.write_all(&[StreamKind::Input as u8])
                .await
                .map_err(|_| "Cannot start the input request.")?;
            write_frame(&mut send, &Open::Assist, MAX_MSG)
                .await
                .map_err(|_| "Cannot reach the paired computer.")?;
            let reply: Result<(), String> = read_frame(&mut recv, MAX_MSG)
                .await
                .map_err(|_| "No permission response. Check Link versions.")?;
            reply?;
            write_frame(&mut send, &action, MAX_MSG)
                .await
                .map_err(|_| "Request interrupted. Inspect the screen before retrying.")?;
            let _ = send.finish();
            let done: Result<(), String> = read_frame(&mut recv, MAX_MSG)
                .await
                .map_err(|_| "Outcome unknown. Inspect before retrying.")?;
            done
        };
        tokio::time::timeout(Duration::from_secs(7), call)
            .await
            .map_err(|_| "Timed out. Check the screen before trying another action.".to_string())?
    }
}

fn point(i: &Inner, p: Point) -> Result<(i32, i32), String> {
    let s = i.sys.sink.screens();
    let m = s
        .monitors
        .get(s.main_index())
        .ok_or("No primary monitor.")?
        .rect;
    if p.width < 2 || p.height < 2 || p.x >= p.width || p.y >= p.height || m.w < 2 || m.h < 2 {
        return Err("Point is outside the shared screen.".into());
    }
    let ratio = (m.w as f64 * p.height as f64) / (m.h as f64 * p.width as f64);
    if (ratio - 1.).abs() > 0.025 {
        return Err("The monitor changed. Take another screenshot.".into());
    }
    let px = |v: u16, n: u16, d: i32| ((v as f64 * (d - 1) as f64) / (n - 1) as f64).round() as i32;
    Ok((m.x + px(p.x, p.width, m.w), m.y + px(p.y, p.height, m.h)))
}
fn printable(code: u16) -> bool {
    matches!(code,4..=39|44..=56)
}
fn chord(i: &Inner, keys: &[u16]) -> Result<(), String> {
    let (&last, mods) = keys.split_last().ok_or("Missing key.")?;
    if mods.len() > 3
        || !mods.iter().all(|k| matches!(k, 224..=227))
        || !(printable(last) || matches!(last,40..=43|58..=69|73..=82))
        || (mods.contains(&224) && mods.contains(&226) && last == 76)
    {
        return Err("Unsupported key combination.".into());
    }
    let sink = &i.sys.sink;
    for k in keys {
        sink.key(Key(*k), true)
    }
    for k in keys.iter().rev() {
        sink.key(Key(*k), false)
    }
    Ok(())
}
async fn apply(i: &Inner, peer: EndpointId, action: Action) -> Result<(), String> {
    check(i, peer)?;
    let sink = &i.sys.sink;
    match action {
        Action::Offer { id, size, digest } => {
            if size > MAX_FILE {
                return Err("Limit per file is 512 MiB.".into());
            }
            i.host.accept_drop(peer, id, size, digest).await?;
        }
        Action::Move(at) => {
            let (x, y) = point(i, at)?;
            sink.warp(x, y);
        }
        Action::Click { at, right, double } => {
            let (x, y) = point(i, at)?;
            sink.warp(x, y);
            let b = if right { Button::Right } else { Button::Left };
            for _ in 0..if double { 2 } else { 1 } {
                check(i, peer)?;
                sink.button(b, true);
                sink.button(b, false);
            }
        }
        Action::Scroll { at, steps } => {
            if !(-20..=20).contains(&steps) {
                return Err("Scroll at most 20 steps.".into());
            }
            let (x, y) = point(i, at)?;
            sink.warp(x, y);
            sink.wheel(0, i32::from(steps) * 120)
        }
        Action::Drag { start, end } => {
            let (x, y) = point(i, start)?;
            let (a, b) = point(i, end)?;
            sink.warp(x, y);
            sink.button(Button::Left, true);
            struct Up<'a>(&'a dyn crate::InputSink);
            impl Drop for Up<'_> {
                fn drop(&mut self) {
                    self.0.button(Button::Left, false);
                }
            }
            let _up = Up(sink.as_ref());
            for n in 1..=16 {
                tokio::time::sleep(Duration::from_millis(12)).await;
                check(i, peer)?;
                sink.warp(x + (a - x) * n / 16, y + (b - y) * n / 16);
            }
        }
        Action::Keys { chord: keys } => chord(i, &keys)?,
        Action::Text { strokes } => {
            if strokes.is_empty()
                || strokes.len() > MAX_TEXT
                || !strokes.iter().all(|(k, _)| printable(*k))
            {
                return Err("Use up to 256 printable US keyboard characters.".into());
            }
            for (k, shift) in strokes {
                check(i, peer)?;
                if shift {
                    chord(i, &[225, k])?
                } else {
                    chord(i, &[k])?
                }
            }
        }
    }
    if let Some(p) = lock(&i.assist).as_mut().filter(|p| p.peer == peer) {
        p.actions += 1
    }
    Ok(())
}
pub(super) async fn receive(
    i: &Inner,
    peer: EndpointId,
    mut send: SendStream,
    mut recv: RecvStream,
) -> anyhow::Result<()> {
    let slot = i.action.try_lock();
    let allowed = check(i, peer).and_then(|_| {
        if slot.is_err() {
            return Err("Already processing an action.".to_owned());
        }
        let mut g = lock(&i.assist);
        let p = g
            .as_mut()
            .filter(|p| p.peer == peer)
            .ok_or("Permission ended.")?;
        if p.last
            .is_some_and(|t| t.elapsed() < Duration::from_millis(75))
        {
            return Err("Please wait between actions.".into());
        }
        p.last = Some(Instant::now());
        Ok(())
    });
    write_frame(&mut send, &allowed, MAX_MSG).await?;
    if allowed.is_ok() {
        let a: Action =
            tokio::time::timeout(Duration::from_secs(2), read_frame(&mut recv, 4096)).await??;
        let result = apply(i, peer, a).await;
        write_frame(&mut send, &result, MAX_MSG).await?;
    }
    let _ = send.finish();
    Ok(())
}

/// Live counters and position only. No button states, keystrokes, URL,
/// clipboard content, file names or stored cursor history.
fn snapshot(i: &Inner) -> Option<PointerReport> {
    if i.sys.sink.blocked_now().is_some() || i.sys.sink.desk() != Desk::Normal {
        return None;
    }
    let mode = i.status.borrow().mode;
    let visible = i.sys.source.visible();
    Some(PointerReport {
        mode: match mode {
            Mode::Off => "off",
            Mode::Ready => "ready",
            Mode::Controlling(_) => "controlling",
            Mode::Controlled(_) => "controlled",
        }
        .into(),
        // A cached injection target is not a measurement of the OS cursor.
        position: i.sys.sink.live_cursor(),
        hidden_by_link: matches!(mode, Mode::Controlling(_)) || i.sys.source.parked(),
        os_visible: visible,
        crossings: i.activity.crossings.load(Ordering::Relaxed),
        file_previews: i.activity.previews.load(Ordering::Relaxed),
        completed_drops: i.activity.completed.load(Ordering::Relaxed),
        websites_opened: i.activity.websites.load(Ordering::Relaxed),
    })
}

pub(super) async fn pointer_reply(
    i: &Inner,
    peer: EndpointId,
    mut send: SendStream,
) -> anyhow::Result<()> {
    let report = if i.host.sharing_pointer(&peer)
        && i.host.check(&peer, Use::Control).is_ok()
        && !i.host.over_internet(&peer)
        && i.cfg.read().unwrap_or_else(|e| e.into_inner()).enabled
    {
        snapshot(i)
    } else {
        None
    };
    write_frame(&mut send, &report, MAX_MSG).await?;
    let _ = send.finish();
    Ok(())
}

impl InputService {
    pub fn pointer(&self) -> Option<PointerReport> {
        snapshot(&self.inner)
    }
    /// Local process only. Keep these out of the peer's pointer protocol.
    pub fn primary_totals(&self) -> Option<(u32, u32, u32)> {
        self.inner.sys.sink.primary_totals()
    }
    pub async fn peer_pointer(&self, peer: EndpointId) -> Option<PointerReport> {
        let conn = self.inner.host.connection(&peer)?;
        let ask = async {
            let (mut send, mut recv) = conn.open_bi().await.ok()?;
            send.write_all(&[StreamKind::Input as u8]).await.ok()?;
            write_frame(&mut send, &Open::Pointer, MAX_MSG).await.ok()?;
            let _ = send.finish();
            let report: Option<PointerReport> = read_frame(&mut recv, 2048).await.ok()?;
            report
        };
        tokio::time::timeout(Duration::from_millis(650), ask)
            .await
            .ok()
            .flatten()
    }
}
