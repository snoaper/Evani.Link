# OpenH264 in Evani.Link: the facts and a recommendation

| | |
|---|---|
| **Written** | 18 November 2026, on branch `docs/licences`, from the code on `main` (`5441458`) and from Cisco's pages as read that day (https://www.openh264.org/BINARY_LICENSE.txt and https://www.openh264.org/faq.html). |
| **For** | The owner, and the Evani.App team who ship Evani.Link inside Evani.App 0.7.0 (public website release, labelled Preview). |
| **Not** | Legal advice. It says what the code and Cisco's published text say. Where a number comes from memory it is marked **[check]**. |

## Decision

**19 Nov 2026 — owner, superseding the decision below:** "Before the stable release, make Evani.Link use only the graphics card's own video maker on other people's PCs, switch to the plain picture mode on a PC that has none, and take the built-in software video maker and its credit out; keep Cisco's download for later."

Done in Evani.Link 0.6.3: OpenH264 is removed from the code, `Cargo.lock`, the notices and `third-party/`. The encoder order is now NVENC (called directly), Media Foundation (hardware encoders only), then picture mode (JPEG). Loading Cisco's own prebuilt library at run time (section 5) is a later step, not started. The rest of this file is the history and background.

**Earlier, 18 Nov 2026 — owner: "Keep it in" (after being told the patent risk). OpenH264 stays as the software fallback in the public Preview.**

What this means in practice:

- The code is unchanged: nothing is removed. The encoder order stays NVENC, Media Foundation, OpenH264, JPEG.
- OpenH264's notice stays in the third-party notices (`THIRD-PARTY-NOTICES.md`, `third-party/openh264/LICENSE`, the "Required text for Cisco's OpenH264" paragraph in `notices/non-crate-components.md`).
- The patent position described below is unchanged, and the owner accepted it knowing it: we build Cisco's source ourselves, so Cisco's patent cover does not apply to us. Section 5 is the way back out if that ever changes (a rights holder writes to us, or Premium starts to be sold); it is a small change.
- Everything below this section is the analysis the decision was made from, kept as background. Its recommendation (drop OpenH264 for the public Preview) was **not** taken.

## 1. What OpenH264 is used for in Link

OpenH264 is Cisco's open-source H.264 video codec. Evani.Link uses **only its encoder**, through the Rust crate `openh264` 0.9.10 (`openh264-sys2`), and **only on Windows** (`crates/link-screen/Cargo.toml`: `[target.'cfg(windows)'.dependencies]`).

It is the **software H.264 encoder of screen sharing**. The sending PC picks an encoder in this order (`crates/link-screen/src/encode/mod.rs`, `make.rs`):

1. NVIDIA's encoder called straight from the graphics driver (`nvEncodeAPI64.dll`, already on the PC).
2. The graphics card's encoder through Windows' Media Foundation (NVIDIA, AMD, Intel).
3. **OpenH264 on the processor**, when neither of those opens: no graphics card, an old card or driver, a virtual machine, a remote-desktop session, or a card that refused the session.
4. JPEG, one picture at a time, when the viewer asks for it or H.264 is not offered (every Mac sender).

What depends on it:

- **Sending a screen from a Windows PC with no usable card encoder.** The picture then goes out at most 1920 x 1080 at 30 a second (`quality.rs`), costing the processor, with 36 to 53 ms to encode a picture (`screen-latency.md`).
- Nothing else. Shared keyboard and mouse, files, jobs, pairing and the app channel do not touch it.
- **The viewing side does not use OpenH264.** Pictures are decoded in the window by WebCodecs `VideoDecoder` (`crates/link-tray/ui/remote.js`, `screens.js`), which is the web view's own decoder (Windows' Media Foundation under WebView2). There is no OpenH264 decoder in Link.
- The code's own wording of the fallback list is "the graphics card's encoder, else Cisco's OpenH264 built from source".

## 2. How it is obtained, and whether Cisco's terms are met

- **Built from source, inside our programs.** `openh264-sys2` compiles Cisco's C++ source into `evani-link-agent.exe` (and the other Windows programs that link `link-screen`). Nothing is bundled as a separate file and **nothing is downloaded at run time** (`h264.rs` line 1: "built from source; no download at run time").
- **So Cisco's binary licence does not apply to us, and neither does Cisco's patent cover.** Cisco's binary licence (BSD plus "Cisco's AVC/H.264 Patent Portfolio License from MPEG LA, at no cost to you") covers only the module **Cisco builds and distributes**. Cisco's FAQ says that if you build the source yourself "the team is responsible for paying all applicable license fees", and that Cisco "will not be liable for any licensing fees incurred by other parties". Cisco's cover also needs the binary to be downloaded to the user's device separately, not integrated into the third-party product before download; and the FAQ says products using Cisco's module "must download it at the time the product or project is installed".
- **What we do meet:** the source code licence, BSD-2-Clause (Copyright (c) 2013 Cisco Systems). Its text is in `third-party/openh264/LICENSE` and ships with the program and in `THIRD-PARTY-NOTICES.md`.
- **What we do not meet, because we are not using Cisco's binary:** the patent cover. We are in the position of any company that ships its own H.264 encoder.
- **The "powered by" notice** ("OpenH264 Video Codec provided by Cisco Systems, Inc.") is a duty of the *binary* licence, not of the source licence. We do not owe it today. Adding it anyway is harmless and is already done in `THIRD-PARTY-NOTICES.md`.

## 3. What dropping it would cost

- **PCs that lose screen sharing: none** if JPEG is kept. JPEG (`jpeg-encoder`, pure Rust, MIT OR Apache-2.0, plus the IJG notice) is already the fallback every viewer can show, it is what a Mac sender sends, and the protocol already negotiates it (`codecs: [H264, JPEG]`).
- **PCs that get worse:** Windows PCs with no usable graphics-card H.264 encoder (no card, an old card, virtual machines, remote-desktop sessions). They would send JPEG pictures instead of software H.264: **a lot more network traffic and processor use at the same sharpness, and a lower frame rate on big screens**. Fine for a desk-to-desk check on a home network, poor over the internet or on a 4K screen. Measured numbers for JPEG against OpenH264 are **not in the repo**; they would need one run on two PCs.
- **PCs that keep everything:** any PC with an NVIDIA, AMD or Intel card made in about the last ten years and a current driver. Their pictures come from the card (60 a second at up to 4K); nothing changes for them.
- **Code to change:** small. `encode::available()` must offer H.264 only when a card encoder exists (today it says "H.264 on every Windows PC"), the software `h264.rs` path and the `openh264` dependency go, and the picture-size caps for the software path go with it. The card encoders are Windows and driver parts (see section 4).
- **Time to licence-clean:** one small change plus a two-PC check. It also shrinks the binary and removes a C++ build step.

## 4. What keeping it risks for a public Preview release

- **The H.264 patent pool.** H.264 is covered by patents licensed through the AVC/H.264 pool, run by MPEG LA (now part of Via LA). The pool's terms apply to makers of encoders and decoders, **free to the end user or not**. As far as I remember, the first 100,000 units a year are free and fees start above that, with a yearly cap **[check with Via LA]**. A Preview download from a public website is distribution of a product containing an encoder, and **Cisco's no-cost cover does not reach it** (section 2). Other holders outside the pool can also claim; Cisco itself says it gives no guarantee about them. The chance of anyone chasing a small Preview is low, but the exposure is real and it grows with downloads.
- **Notice duties if we kept it:** reproduce the BSD-2-Clause text and Cisco's copyright (done), and, only if we ever switched to Cisco's binary, show "OpenH264 Video Codec provided by Cisco Systems, Inc." where other licence information is shown (the About page and the notices file), and reproduce Cisco's binary licence text.
- **The way to be fully covered by Cisco instead of by us:** do not compile OpenH264 in. Download Cisco's binary at install or first use, directly from Cisco, on the user's PC, unchanged, with the notice above (what Firefox does). That would add a run-time download (a new network connection, and a new failure case on offline PCs), which Evani.Link's "nothing from outside" design avoids.
- **The graphics-card encoders are not free of the question either**, but the position is different: the encoder is code inside Windows or the vendor's driver, which Microsoft and the card makers already license, and Evani.Link only asks Windows to use it. That is the usual and accepted route for apps; it carries far less risk than shipping our own encoder.
- **The viewer decoder** is the web view's own (Windows). Same reasoning.

## 5. Recommendation

**Drop OpenH264 from the public Preview build: keep the graphics-card encoders and JPEG, and say in About that PCs without a card encoder share their screen as JPEG.** Reason in one sentence: it removes the only H.264 encoder we would be shipping ourselves, so the Preview needs no patent licence or Cisco download, and the only cost is a lower-quality picture on the few Windows PCs that have no card encoder.

Until that change is made, the private beta can stay as it is (the owner's decision of 17 November), and nobody outside his circle should get a build that contains OpenH264.

Sources read: https://www.openh264.org/BINARY_LICENSE.txt, https://www.openh264.org/faq.html; `crates/link-screen/Cargo.toml`, `src/encode/{mod,h264}.rs`, `src/make.rs`, `src/quality.rs`; `crates/link-tray/ui/{remote,screens}.js`; `CREDITS.md`; `docs/RELEASE-READINESS.md` section 6 item 4.
