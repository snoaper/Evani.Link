//! An agent-side producer for the Evani.Link Core Media I/O extension.
//! Keep all potentially blocking hardware calls on one dedicated thread.
use crate::{
    nv12,
    wire::{FRAME_BYTES, HEIGHT, WIDTH},
};
use std::{
    ffi::c_void,
    ptr::NonNull,
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};

unsafe extern "C" {
    fn el_camera_setup() -> i32;
    fn el_camera_connect() -> *mut c_void;
    fn el_camera_disconnect(ctx: *mut c_void);
    fn el_camera_demand(ctx: *mut c_void) -> i32;
    fn el_camera_push(ctx: *mut c_void, frame: *const u8, size: usize) -> i32;
    fn el_camera_decode(
        data: *const u8,
        length: usize,
        out: *mut u8,
        size: usize,
        w: &mut u32,
        h: &mut u32,
    ) -> i32;
}

/// Read-only. No discovery, activation or capture on preview builds.
pub fn setup() -> crate::setup::SetupState {
    use crate::setup::SetupState;
    // SAFETY: returns a status code. No pointers cross this call.
    match unsafe { el_camera_setup() } {
        1 => SetupState::Ready,
        0 => SetupState::NotSetUp,
        _ => SetupState::Unsupported,
    }
}

pub struct Decoder(Vec<u8>);
impl Default for Decoder {
    fn default() -> Self {
        Self(vec![0; WIDTH as usize * HEIGHT as usize * 4])
    }
}
impl Decoder {
    pub fn decode(&mut self, data: &[u8], out: &mut Vec<u8>) -> anyhow::Result<bool> {
        let (mut width, mut height) = (0, 0);
        // SAFETY: ImageIO reads only the given data and draws into a separate
        // fixed-size buffer. Neither reference is retained across the call.
        let ok = unsafe {
            el_camera_decode(
                data.as_ptr(),
                data.len(),
                self.0.as_mut_ptr(),
                self.0.len(),
                &mut width,
                &mut height,
            )
        };
        anyhow::ensure!(
            ok == 1 && (2..=WIDTH).contains(&width) && (2..=HEIGHT).contains(&height),
            "Invalid camera JPEG"
        );
        Ok(nv12::from_bgra(
            width as usize,
            height as usize,
            &self.0,
            width as usize * 4,
            out,
        ))
    }
}

struct Connection(NonNull<c_void>);
impl Connection {
    fn open() -> Option<Self> {
        // SAFETY: the owned connection never leaves this worker.
        NonNull::new(unsafe { el_camera_connect() }).map(Self)
    }
    fn demand(&self) -> Option<bool> {
        // SAFETY: the handle stays alive for the call.
        match unsafe { el_camera_demand(self.0.as_ptr()) } {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn send(&self, image: Option<&[u8]>) -> bool {
        let (base, size) = match image {
            Some(data) if data.len() == FRAME_BYTES => (data.as_ptr(), data.len()),
            Some(_) => return false,
            None => (std::ptr::null(), 0),
        };
        // SAFETY: bytes are copied into an owned pixel buffer. Null plus
        // zero is the explicit request for black.
        unsafe { el_camera_push(self.0.as_ptr(), base, size) == 1 }
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the connection came from open and cannot be cloned.
        unsafe { el_camera_disconnect(self.0.as_ptr()) }
    }
}

#[derive(Default)]
struct Slot {
    closed: bool,
    requested: bool,
    image: Option<(Instant, Vec<u8>)>,
    clear: bool,
}
impl Slot {
    fn reset(&mut self, requested: bool) {
        self.image = None;
        self.clear = false;
        self.requested = requested;
    }
    fn put(&mut self, frame: Option<Vec<u8>>) {
        if !self.requested || self.closed {
            return;
        }
        self.image = frame
            .filter(|bytes| bytes.len() == FRAME_BYTES)
            .map(|bytes| (Instant::now(), bytes));
        self.clear = self.image.is_none();
    }
}

#[derive(Default)]
struct Queue {
    slot: Mutex<Slot>,
    wake: Condvar,
}
impl Queue {
    fn lock(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wait(&self, delay: Duration) {
        let slot = self.lock();
        if !slot.closed && slot.image.is_none() && !slot.clear {
            drop(self.wake.wait_timeout(slot, delay));
        }
    }
}

pub struct Producer(Arc<Queue>);
impl Producer {
    pub fn start(demand: Box<dyn Fn(bool) + Send + Sync>) -> Result<Self, String> {
        let q = Arc::new(Queue::default());
        let target = q.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::Builder::new()
            .name("evani-virtual-camera".into())
            .spawn(move || {
                let Some(connection) = Connection::open() else {
                    return;
                };
                if tx.send(()).is_err() {
                    return;
                }
                run(target, demand, connection);
            })
            .map_err(|e| e.to_string())?;
        rx.recv_timeout(Duration::from_secs(5)).map_err(|_| {
            q.lock().closed = true;
            q.wake.notify_one();
            "Check Evani.Link Camera in System Settings on this Mac.".to_string()
        })?;
        Ok(Self(q))
    }
    pub fn picture(&self, pixels: Option<Vec<u8>>) {
        self.0.lock().put(pixels);
        self.0.wake.notify_one();
    }
}
impl Drop for Producer {
    fn drop(&mut self) {
        let mut slot = self.0.lock();
        slot.closed = true;
        slot.reset(false);
        self.0.wake.notify_one();
    }
}

fn run(q: Arc<Queue>, demand: Box<dyn Fn(bool) + Send + Sync>, first: Connection) {
    let mut device = Some(first);
    let mut checking = Instant::now();
    let mut live = false;
    while !q.lock().closed {
        if device.is_none() {
            if live {
                q.lock().reset(false);
                demand(false);
                live = false;
            }
            q.wait(Duration::from_secs(2));
            if q.lock().closed {
                break;
            }
            device = Connection::open();
            checking = Instant::now();
        }
        let Some(writer) = device.as_ref() else {
            continue;
        };
        if Instant::now() >= checking {
            let Some(active) = writer.demand() else {
                device = None;
                continue;
            };
            checking = Instant::now() + Duration::from_millis(100);
            if active != live {
                let mut slot = q.lock();
                if slot.closed {
                    break;
                }
                slot.reset(active);
                drop(slot);
                live = active;
                demand(active);
            }
        }
        let (image, clear) = {
            let mut slot = q.lock();
            if slot.closed {
                break;
            }
            (slot.image.take(), std::mem::take(&mut slot.clear))
        };
        if live && (image.is_some() || clear) {
            let pixels = image.filter(|(when, _)| when.elapsed() < Duration::from_millis(150));
            if !writer.send(pixels.as_ref().map(|(_, data)| data.as_slice())) {
                device = None;
            }
        } else {
            q.wait(checking.saturating_duration_since(Instant::now()));
        }
    }
    if live && let Some(writer) = device {
        writer.send(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_current_reader_gets_the_latest_complete_picture() {
        let mut slot = Slot::default();
        slot.put(Some(nv12::black()));
        assert!(slot.image.is_none());
        slot.reset(true);
        slot.put(Some(vec![2; FRAME_BYTES]));
        slot.put(Some(vec![3; FRAME_BYTES]));
        assert_eq!(slot.image.as_ref().unwrap().1[0], 3);
        slot.put(Some(vec![1; FRAME_BYTES - 1]));
        assert!(slot.clear && slot.image.is_none());
        slot.put(Some(nv12::black()));
        slot.reset(false);
        assert!(slot.image.is_none() && !slot.requested);
    }
    #[test]
    fn short_and_invalid_jpeg_are_refused() {
        let mut decoder = Decoder::default();
        for bytes in [&[][..], &[0, 1, 2, 3], &[255, 216, 255, 217]] {
            assert!(decoder.decode(bytes, &mut Vec::new()).is_err());
        }
    }
}
