## Pieces that are not Cargo packages

This part is written by hand (it is read by `scripts/make-notices.mjs` into `THIRD-PARTY-NOTICES.md`). Check it at every release (docs/NOTICES.md, step 5). Checked on 19 November 2026 against branch `fix/hw-encoders-only` `ad1f374` (on `main` `453be0b`).

| Piece | Used by | Licence and what we owe | Where it is dealt with |
|---|---|---|---|
| **H.264 patents** (AVC/H.264 pool, MPEG LA / Via LA) | Any H.264 encoder or decoder we ship ourselves | Not a copyright licence: a patent licence question for products that contain an encoder. None since 0.6.3: Evani.Link ships no H.264 encoder or decoder of its own. Video is encoded only by the graphics card's encoder (Windows Media Foundation hardware encoders from the card's driver, or NVIDIA's driver called directly) and decoded by WebView2's WebCodecs, all of which belong to Windows, Microsoft and the card makers. Re-check if a software H.264 encoder or decoder is ever added. | `docs/OPENH264-DECISION.md` section 4 |
| **Microsoft Edge WebView2 Runtime** | `evani-link-tray` (Tauri draws its window in WebView2); also the H.264 *decoder* the viewer uses (WebCodecs) | Microsoft's proprietary runtime, under Microsoft's own licence terms for the WebView2 Runtime. **Not bundled and not shipped by Evani.Link**: it is part of Windows 11 and of current Microsoft Edge. Only the Rust bindings (`webview2-com`, MIT, listed in the tray's package list) are ours. If Evani.App ever bundles Microsoft's bootstrapper or the fixed-version runtime in an installer, Microsoft's redistribution terms must be read and met then. | Nothing to ship today; the release checklist says to re-check if an installer starts to carry it |
| **NVIDIA's encoder interface** (`nvEncodeAPI.h` declarations, written out in `crates/link-screen/src/encode/nvenc.rs`) | `evani-link-agent` and `evani-link` | MIT, "Copyright (c) 2010-2023 NVIDIA Corporation", from FFmpeg's nv-codec-headers n12.1.14.0. Notice kept. `nvEncodeAPI64.dll` itself belongs to NVIDIA's driver, is loaded from the Windows system folder, and is **not** shipped or downloaded by us. | `third-party/nvidia-nvenc-interface/LICENSE` |
| **VCamSample** (Simon Mourier, https://github.com/smourier/VCamSample), adapted (0.6.3) | `evani-link-camera-setup` carries the camera component built from it (`evani-link-camera.dll`, installed in `%ProgramFiles%\Evani.Link\Camera` on the PC that uses another PC's camera); not the agent, the tray, the command line or the updater | MIT, "Copyright (c) 2024-2026 Simon Mourier". Our component started from its code and was reshaped (pictures from Evani.Link's own locked-down pipe, NV12 then RGB32 on the processor, its own status pictures; WIL and the frame generator removed). Keep the copyright and permission notice with the code and the program (done: `crates/link-vcam/component/LICENSE`, a credit line at the top of every file there, the text below, and `CREDITS.md`). | `crates/link-vcam/component/LICENSE`; `CREDITS.md` "VCamSample" |
| **Windows' own libraries** (`wlanapi.dll`, Media Foundation, Direct3D, DXGI, `netsh`, PowerShell) | Windows programs | Part of Windows; called through documented interfaces; not shipped. | none |
| **Iroh 1.4.1, a patched copy** (`vendor/iroh`, one change: feature `no-n0-relays`) | All four programs | MIT OR Apache-2.0, plus `LICENSE-BSD3` (code derived from the Tailscale client, Copyright (c) 2020 Tailscale Inc & AUTHORS; **any binary that includes Iroh must reproduce this notice**). Our change is described in `vendor/iroh/EVANI-PATCH.md`. It is a normal crate in the package lists, with the extra notice below. | `third-party/iroh/`, `CREDITS.md` |
| **`webpki-roots`** (Mozilla's list of web certificate authorities, as data) | Programs that link Iroh's relay code | CDLA-Permissive-2.0; keep the text. It is also a crate in the lists. | `third-party/webpki-roots/` |
| **The QR code maker** (`crates/link-tray/ui/qr.js`) | `evani-link-tray` window | Written for Evani.Link from ISO/IEC 18004; no third-party code. | none |
| **The tray window's HTML, CSS and JavaScript** (`crates/link-tray/ui/`) | `evani-link-tray` | Evani.Link's own; no JavaScript library, font or image from outside is included (checked: no `<script src>` or `@font-face` from another party). | none |
| **Icons** (`crates/link-tray/icons/`) | `evani-link-tray` | Evani's own artwork. | none |
| **Relay and introduction servers** (`hints/`, Dockerfile) | Not in any program | Server recipe only, not shipped inside the programs. The relay image it builds would carry its own licences (iroh-relay, MIT OR Apache-2.0); not part of these notices. | `hints/deploy.md` |
| **Downloaded at build time** | Building from source | Rust crates from crates.io (all in the package lists), the Rust toolchain (`rust-toolchain.toml`), and for the installer NSIS. The programs themselves are built with `+crt-static`, so Microsoft's C runtime is **inside** the `.exe` files: Microsoft's Visual C++ runtime redistribution terms (the `vcruntime` / UCRT static libraries are part of the Visual Studio Build Tools licence, which allows redistribution in compiled programs). No notice is required beyond the Visual Studio terms the builder already accepted. | `.cargo/config.toml` |
| **Downloaded at run time** | none | The programs download nothing from third parties at run time. The updater checks Evani's own update list (placeholder keys, so no update is accepted yet). Introductions use n0's hints server only in builds without `release-hints`; the public build is built with `release-hints`. | `docs/HANDOVER.md` section 5 |

### Required text for VCamSample (the camera component)

MIT License

Copyright (c) 2024-2026 Simon Mourier

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

### Required text for Iroh's BSD-3 part

Parts of Iroh's `src/socket` code are derived from the Tailscale client, BSD 3-Clause, Copyright (c) 2020 Tailscale Inc & AUTHORS. The full text is in `third-party/iroh/LICENSE-BSD3`.
