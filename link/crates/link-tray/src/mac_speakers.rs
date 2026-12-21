//! Render Link's stereo stream through the system mixer. Avoid changing
//! the physical stream format or sample rate of a display or USB speaker.
use super::{Arc, AtomicBool, Buffer, HZ, Mutex, Ordering};
use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use cpal::traits::{DeviceTrait, HostTrait};
use objc2_audio_toolbox::{
    AudioQueueAllocateBuffer, AudioQueueBufferRef, AudioQueueDispose, AudioQueueEnqueueBuffer,
    AudioQueueNewOutput, AudioQueueRef, AudioQueueSetProperty, AudioQueueStart,
    kAudioQueueProperty_CurrentDevice,
};
use objc2_core_audio_types::{
    AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsPacked,
    kAudioFormatLinearPCM,
};
use std::{
    ffi::c_void,
    ptr::{self, NonNull},
    sync::atomic::AtomicU32,
    time::{Duration, Instant},
};

// Three interleaved ten millisecond buffers. Audio Queue handles conversion
// to the actual output, including devices with non-48 kHz hardware.
const FRAMES: usize = HZ as usize / 100;
const BYTES: u32 = (FRAMES * size_of::<[f32; 2]>()) as u32;

struct Render {
    frames: Arc<Mutex<Buffer>>,
    failed: Arc<AtomicBool>,
    callbacks: AtomicU32,
    closing: AtomicBool,
}

impl Render {
    fn fill(&self, out: &mut [[f32; 2]]) {
        // Never block the audio thread on a new packet.
        if let Ok(mut buffer) = self.frames.try_lock() {
            for frame in out {
                *frame = buffer.next(HZ);
            }
        } else {
            out.fill([0.; 2]);
        }
    }
}

unsafe extern "C-unwind" fn render(
    ctx: *mut c_void,
    queue: AudioQueueRef,
    buffer: AudioQueueBufferRef,
) {
    // SAFETY: the queue has a retained Render until synchronous disposal.
    // These are the only buffers we allocated. Apple returns them exclusively
    // to this callback until we enqueue them again.
    let state = unsafe { &*ctx.cast::<Render>() };
    if state.closing.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: Core Audio owns this buffer and its aligned audio storage.
    unsafe {
        if (*buffer).mAudioDataBytesCapacity < BYTES {
            state.failed.store(true, Ordering::Release);
            return;
        }
        let audio = std::slice::from_raw_parts_mut(
            (*buffer).mAudioData.cast::<[f32; 2]>().as_ptr(),
            FRAMES,
        );
        state.fill(audio);
        (*buffer).mAudioDataByteSize = BYTES;
        if AudioQueueEnqueueBuffer(queue, buffer, 0, ptr::null()) != 0 {
            state.failed.store(true, Ordering::Release);
        }
    }
    state.callbacks.fetch_add(1, Ordering::Relaxed);
}

fn default_id() -> Option<cpal::DeviceId> {
    cpal::default_host().default_output_device()?.id().ok()
}

pub(super) struct Queue {
    raw: AudioQueueRef,
    state: Arc<Render>,
    device: cpal::DeviceId,
    follow_default: bool,
    checked: Instant,
    last_callbacks: u32,
}

// SAFETY: only the owner moves or disposes the queue, which uses Core
// Audio's own callback thread. No run loop or thread-local state is used.
unsafe impl Send for Queue {}

impl Queue {
    pub(super) fn open(
        output: Option<&str>,
        frames: Arc<Mutex<Buffer>>,
        failed: Arc<AtomicBool>,
    ) -> Option<Self> {
        let device = match output {
            Some(id) => id.parse::<cpal::DeviceId>().ok()?,
            None => default_id()?,
        };
        if device.host() != cpal::HostId::CoreAudio || device.id().is_empty() {
            return None;
        }
        let state = Arc::new(Render {
            frames,
            failed,
            callbacks: AtomicU32::new(0),
            closing: AtomicBool::new(false),
        });
        let mut format = AudioStreamBasicDescription {
            mSampleRate: f64::from(HZ),
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
            mBytesPerPacket: 8,
            mFramesPerPacket: 1,
            mBytesPerFrame: 8,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 32,
            mReserved: 0,
        };
        let mut raw = ptr::null_mut();
        let ctx = Arc::into_raw(state.clone());
        // SAFETY: format and output slot are valid for this call. The extra
        // Arc belongs to the callback until disposal, including early exits.
        unsafe {
            if AudioQueueNewOutput(
                NonNull::from(&mut format),
                Some(render),
                ctx.cast_mut().cast(),
                None,
                None,
                0,
                NonNull::from(&mut raw),
            ) != 0
                || raw.is_null()
            {
                drop(Arc::from_raw(ctx));
                return None;
            }
        }
        let queue = Self {
            raw,
            state,
            device,
            follow_default: output.is_none(),
            checked: Instant::now(),
            last_callbacks: 0,
        };
        // SAFETY: change the route of this queue only. A missing named
        // device must fail closed instead of playing on a different output.
        unsafe {
            if !queue.follow_default {
                let uid = CFString::new(queue.device.id());
                let mut value = uid.as_concrete_TypeRef();
                if AudioQueueSetProperty(
                    raw,
                    kAudioQueueProperty_CurrentDevice,
                    NonNull::from(&mut value).cast(),
                    size_of::<CFStringRef>() as u32,
                ) != 0
                {
                    return None;
                }
            }
            for _ in 0..3 {
                let mut buffer = ptr::null_mut();
                if AudioQueueAllocateBuffer(raw, BYTES, NonNull::from(&mut buffer)) != 0
                    || buffer.is_null()
                {
                    return None;
                }
                (*buffer)
                    .mAudioData
                    .cast::<u8>()
                    .as_ptr()
                    .write_bytes(0, BYTES as usize);
                (*buffer).mAudioDataByteSize = BYTES;
                if AudioQueueEnqueueBuffer(raw, buffer, 0, ptr::null()) != 0 {
                    return None;
                }
            }
            if AudioQueueStart(raw, ptr::null()) != 0 {
                return None;
            }
        }
        Some(queue)
    }

    pub(super) fn healthy(&mut self) -> bool {
        if self.checked.elapsed() < Duration::from_secs(2) {
            return true;
        }
        self.checked = Instant::now();
        let now = self.state.callbacks.load(Ordering::Relaxed);
        if now == self.last_callbacks {
            return false;
        }
        self.last_callbacks = now;
        !self.follow_default || default_id().as_ref() == Some(&self.device)
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        self.state.closing.store(true, Ordering::Release);
        // SAFETY: we uniquely own this queue. Synchronous disposal finishes
        // all callbacks before we release their extra reference. On error
        // retain that reference so a late callback still sees closing=true.
        unsafe {
            if AudioQueueDispose(self.raw, true) == 0 {
                drop(Arc::from_raw(Arc::as_ptr(&self.state)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_reads_interleaved_stereo_and_never_waits_for_a_packet() {
        let render = Render {
            frames: Arc::new(Mutex::new(Buffer::new())),
            failed: Arc::new(AtomicBool::new(false)),
            callbacks: AtomicU32::new(0),
            closing: AtomicBool::new(false),
        };
        let mut audio = [[1.; 2]; FRAMES];
        {
            let mut queue = render.frames.lock().unwrap();
            render.fill(&mut audio);
            assert_eq!(audio, [[0.; 2]; FRAMES]);
            for seq in 0..2 {
                queue.push(&link_api::mic::AudioRecord {
                    gap: false,
                    seq,
                    pts_us: 0,
                    captured_unix_ms: 0,
                    pcm: [0, 64, 0, 224].repeat(super::super::SAMPLES),
                });
            }
        }
        for _ in 0..4 {
            render.fill(&mut audio);
            assert_eq!(audio, [[0.5, -0.25]; FRAMES]);
        }
        render.fill(&mut audio);
        assert_eq!(audio, [[0.; 2]; FRAMES]);
    }

    #[test]
    fn a_missing_speaker_cannot_fall_back_to_the_default() {
        assert!(super::super::Player::open(Some("invalid")).is_none());
    }

    #[test]
    fn hosted_mac_queue_consumes_silence_on_the_default_and_named_output() {
        if std::env::var("RUNNER_ENVIRONMENT").as_deref() != Ok("github-hosted")
            || std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true")
        {
            return;
        }
        let Some(device) = default_id() else {
            eprintln!("Hosted Mac has no output device. Tested the stereo buffers in memory.");
            return;
        };
        let named = device.to_string();
        for output in [None, Some(named.as_str())] {
            let player = super::super::Player::open(output).expect("hosted Mac speaker");
            let start = Instant::now();
            while player.queue.state.callbacks.load(Ordering::Acquire) < 8 {
                assert!(
                    start.elapsed() < Duration::from_secs(5),
                    "Mac output stalled"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(!player.failed.load(Ordering::Relaxed));
            assert_eq!(default_id().as_ref(), Some(&device));
            eprintln!(
                "Mac rendered silent stereo buffers, explicit output = {}",
                output.is_some()
            );
        }
    }
}
