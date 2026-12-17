# Credits and licences

## Iroh

Iroh (n0-computer), https://github.com/n0-computer/iroh, MIT OR Apache-2.0

Evani.Link uses Iroh 1.4.1 as a library (crates `iroh`, `iroh-base`, `iroh-relay` and
their dependencies) for dialling by public key, the encrypted QUIC link, hole punching,
path information and the optional relay. The code here calls Iroh's public API.

**One patched copy (since 0.2.4):** [`vendor/iroh/`](vendor/iroh/) is the published
`iroh` 1.4.1 crate with one small Evani.Link change, used through `[patch.crates-io]`:
a feature `no-n0-relays` that release builds switch on, so `RelayMode::Default` and
`RelayMode::Staging` resolve to an empty relay map and n0's relay host names are not
linked into the release programs (BUILD-PLAN M11a check 1). Iroh 1.4.1 has no setting
that does this. The change is described line by line in
[`vendor/iroh/EVANI-PATCH.md`](vendor/iroh/EVANI-PATCH.md); the folder keeps Iroh's
`LICENSE-MIT`, `LICENSE-APACHE` and `LICENSE-BSD3`. Modified from Iroh (n0-computer),
https://github.com/n0-computer/iroh, MIT OR Apache-2.0.

Iroh's licence texts are kept in [`third-party/iroh/`](third-party/iroh/):

| File | What it is |
|---|---|
| `LICENSE-MIT` | Iroh's MIT licence, Copyright 2025 N0, INC. (from the Iroh repository) |
| `LICENSE-APACHE` | Iroh's Apache License 2.0 (from the Iroh repository) |
| `LICENSE-BSD3` | Shipped inside the `iroh` 1.4.1 crate: parts of Iroh's `src/socket` code are derived from the Tailscale client, BSD 3-Clause, Copyright (c) 2020 Tailscale Inc & AUTHORS. Any binary that includes Iroh must reproduce this notice. |

The BSD-3 notice belongs to Iroh's own code. It is kept because Iroh requires it,
not because anything was taken from Tailscale by this project.

## VCamSample

VCamSample (smourier/VCamSample): a worked Windows 11 virtual camera, https://github.com/smourier/VCamSample, MIT.

The camera component of camera sharing (0.6.4, `crates/link-vcam/component/`, built into
`evani-link-camera.dll`) started from VCamSample's code and was reshaped to fit Evani.Link:
its pictures come only from the signed-in user's own Evani.Link agent over a locked-down
pipe, as NV12 (then RGB32) on the processor, with its own status pictures ("NO SIGNAL",
"BLOCKED BY WINDOWS CAMERA PRIVACY"); WIL and the sample's frame generator were removed,
and it refuses to start from anywhere but Program Files. Modified from VCamSample (Simon
Mourier), MIT: its `LICENSE` (Copyright (c) 2024-2026 Simon Mourier) is kept beside the code
in [`crates/link-vcam/component/LICENSE`](crates/link-vcam/component/LICENSE), and every
file there starts with a credit line.

## Ideas only, nothing copied

- Tailscale, "How NAT traversal works", https://tailscale.com/blog/how-nat-traversal-works
  (article, all rights reserved). No code or text copied.
- Microsoft's documentation of the Windows 11 virtual camera,
  `MFCreateVirtualCamera`, https://learn.microsoft.com/en-us/windows/win32/api/mfvirtualcamera/nf-mfvirtualcamera-mfcreatevirtualcamera,
  and Phone Link's "connected camera" (Microsoft documentation). How a per-user, session-only
  virtual camera is made (camera sharing, 0.6.4). No code or text copied.
- How Phone Link, Apple's Continuity Camera
  (https://support.apple.com/guide/platform-support/sup60beac13c/web), Remote Desktop and
  camera apps share cameras, and what their users complain about (documentation and forum
  posts). The behaviour only: a switch per device on the PC that owns the camera, plain status
  on both PCs, "Windows privacy blocked this" in words instead of a black picture, "No signal"
  when nothing comes. No code or text copied.
- Syncthing, Block Exchange Protocol v1, https://docs.syncthing.net/specs/bep-v1.html.
  The idea of pairing once and pinning the other device's key. No code or text copied.
- Magic Wormhole, https://github.com/magic-wormhole/magic-wormhole (MIT). The idea of a
  short spoken code such as `4-amber-kite` that feeds a password-authenticated key
  exchange. No code, text or word list copied: the pairing protocol and its 256-word
  list (`src/code.rs`) are this project's own.
- Sunshine (LizardByte), https://github.com/LizardByte/Sunshine (GPL-3.0). The recipe
  for a low-delay game picture (since 0.4.0): the encoder set for low delay with
  constant bitrate and room for one picture, no lookahead, no pictures that wait for
  later ones, a key picture only on request, scaling and colour conversion on the
  graphics card, a steady rhythm on a still screen, the card's work ahead of a game's.
  No code or text copied.
- Moonlight, https://github.com/moonlight-stream/moonlight-common-c and
  https://github.com/moonlight-stream/moonlight-qt (GPL-3.0). How a viewer copes with
  loss (since 0.4.0): the newest picture wins, a late or damaged picture is dropped
  and a fresh key picture asked for, smooth before sharp. No code or text copied.
- Delay measurement write-ups: Stratus, https://stratus-alh.pages.dev/blogs/blog-stratus-performance/,
  and the Vay and RidgeRun articles on glass-to-glass delay (articles, all rights
  reserved). The idea of stamping each stage, taking out the clock difference with
  round trips, and reading a time mark off the shown picture. No code or text copied.
- NVIDIA's documentation: the NVENC Video Encoder API programming guide (Video Codec
  SDK 13.0) and the developer forum thread "NVENC H.264 encoder MFT latency increases
  when framerate is limited" (proprietary documentation). Which settings give a low
  delay, and that the Windows encoder route holds each picture back by one. No code or
  text copied; the interface declarations come from the MIT-licensed header below.

## Pairing and settings crates

| Crate | Licence | What for |
|---|---|---|
| `spake2` 0.5.0-pre.0 (RustCrypto, https://github.com/RustCrypto/PAKEs) | MIT OR Apache-2.0 | The SPAKE2 key exchange keyed by the pairing code. Used as a library. It brings `hkdf` and `hmac` (RustCrypto, MIT OR Apache-2.0); its curve code is the `curve25519-dalek` that Iroh already uses. The crate says it has had no independent security audit. |
| `dirs` 7 and `dirs-sys` 0.5 (https://codeberg.org/dirs/dirs-rs) | MIT OR Apache-2.0 | Finds the per-user settings folder on Windows and macOS. |
| `option-ext` 0.2.0 (https://github.com/soc/option-ext) | MPL-2.0 | A tiny helper that `dirs-sys` needs. Used unchanged as a library. Its source is at https://crates.io/crates/option-ext/0.2.0 and the link above; its licence text is in [`third-party/option-ext/`](third-party/option-ext/) and travels with the program. |

## Data shipped inside Iroh's dependencies

| Crate | Licence | What for |
|---|---|---|
| `webpki-roots` 1.0.12 (https://github.com/rustls/webpki-roots) | CDLA-Permissive-2.0 | The list of web certificate authorities (from Mozilla's list) that Iroh's relay and address-lookup code use to check the introductions server's certificate. Comes in through `iroh-relay` and `iroh-dns`; used unchanged. Its licence text is in [`third-party/webpki-roots/`](third-party/webpki-roots/) and travels with the program. |

## Other crates

`tokio`, `anyhow`, `blake3`, `postcard`, `serde`, `serde_json`, `getrandom` and
`n0-future` are used as ordinary dependencies under their own licences: `tokio` MIT;
`anyhow`, `postcard`, `serde`, `serde_json`, `getrandom` and `n0-future` MIT OR
Apache-2.0; `blake3` CC0-1.0 OR Apache-2.0 (OR Apache-2.0 WITH LLVM-exception).
`blake3`, `postcard`, `serde`, `serde_json`, `getrandom` and `n0-future` were already
part of Iroh's own dependency tree.

## Screen sharing crates

Screen sharing (`crates/link-screen`) sends one paired computer's screen to another
over the Evani.Link connection. Capture uses the operating system's own interfaces
(DXGI Desktop Duplication and GDI on Windows, ScreenCaptureKit on macOS) through the
`windows` and `objc2` crates already listed by the workspace. No streaming service,
runtime or SDK from anyone else is used.

| Crate | Licence | What for |
|---|---|---|
| `jpeg-encoder` 0.7.1 (https://github.com/vstroebel/jpeg-encoder) | (MIT OR Apache-2.0) AND IJG | JPEG pictures, the fallback every viewer can show. This software is based in part on the work of the Independent JPEG Group. Texts in [`third-party/jpeg-encoder/`](third-party/jpeg-encoder/). |
| `objc2-screen-capture-kit`, `objc2-core-graphics`, `objc2-core-foundation` 0.3 and `block2` 0.6 (https://github.com/madsmtm/objc2) | Zlib OR Apache-2.0 OR MIT (`block2`: MIT) | Calls to Apple's ScreenCaptureKit on macOS. |

**NVIDIA's encoder interface (since 0.4.0).** On an NVIDIA graphics card the H.264
encoder is the one inside the graphics driver (`nvEncodeAPI64.dll`, part of every NVIDIA
driver from 531.61 on). Evani.Link loads it from the Windows system folder when a screen
is shared; nothing of NVIDIA's is downloaded, bundled or shipped. To call it,
`crates/link-screen/src/encode/nvenc.rs` declares the structures and constants of
NVIDIA's interface (version 12.1) in Rust. Those declarations are Evani.Link's own
text, written from NVIDIA's interface header `nvEncodeAPI.h` as published in FFmpeg's
nv-codec-headers n12.1.14.0 (https://github.com/FFmpeg/nv-codec-headers), whose own
notice reads "Copyright (c) 2010-2023 NVIDIA Corporation" under the MIT licence; their
sizes and offsets are checked at compile time against that header's. No other NVIDIA
file was used, and none of the Video Codec SDK's sample code. The notice is kept in
[`third-party/nvidia-nvenc-interface/`](third-party/nvidia-nvenc-interface/) and
travels with the program.

Wi-Fi's media streaming mode (since 0.4.0) is asked for through Windows' own
`wlanapi.dll`, with Evani.Link's own declarations of the few calls it needs (checked
against the Windows SDK); no third-party code.

## Shared keyboard and mouse crates and credits

Shared keyboard and mouse, "Paste from" and file drag (`crates/link-input`) are
Evani.Link's own work, built fresh on Microsoft's documented Windows APIs and Apple's
documentation. Capture, injection and drag call the systems directly (low-level hooks,
`SendInput`, OLE drag and drop and the shell's virtual-file formats on Windows;
`CGEventTap` and `CGEvent` on macOS). No code from another KVM or drag project was
copied, and no upstream code from Deskflow, Input Leap, Barrier, Synergy or lan-mouse
(GPL) was read or used. The file drag also follows ideas from the owner's own commits
in his Deskflow fork (only files he wrote), redone in Rust.

| Crate or project | Licence | What for |
|---|---|---|
| PowerToys Mouse Without Borders (https://github.com/microsoft/PowerToys), Copyright (c) Microsoft Corporation | MIT | Behaviour ideas only: marking injected events so capture ignores them, clipboard debounce and same-content checks, size limits, and fetching files only when they are pasted. Its encryption was not used. |
| `arboard` 3.6 (https://github.com/1Password/arboard) | MIT OR Apache-2.0 | Reading and writing the clipboard: text, pictures and copied file lists. |
| `png` 0.18 (https://github.com/image-rs/image-png) | MIT OR Apache-2.0 | Pictures on the clipboard travel and are saved as PNG. |
| `core-graphics` 0.25 and `core-foundation` 0.10 (https://github.com/servo/core-foundation-rs) | MIT OR Apache-2.0 | macOS event tap and event posting. |

## Microphone sharing crates (0.6.4)

Microphone sharing (`crates/link-audio`) lets a paired PC on the home network listen to this
PC's microphone inside Evani.App. The sound is sent uncompressed (16-bit, 48 kHz, one channel)
on Evani.Link's own connection; no codec library, driver or streaming service from anyone else
is used. Other apps don't see it as a microphone (that needs a driver, which isn't part of this
version).

| Crate | Licence | What for |
|---|---|---|
| `cpal` 0.18 (https://github.com/RustAudio/cpal) | Apache-2.0 | Opening the default microphone through the system's own audio interfaces (WASAPI on Windows, Core Audio on macOS), only while someone listens. |
