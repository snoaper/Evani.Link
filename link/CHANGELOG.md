# Evani.Link changelog

Each version is one installer. A version is never re-issued with changes: a changed build
gets the next version (see "Versions" in `README.md`). Open About in the app, or run
`evani-link status`, to see the version and the build (short git commit and build date).

## Apple Developer ID signing, build 0.7.21

- The official Mac release uses the same Apple developer team for the app, its five helpers and the microphone component. The embedded package uses the team's Developer ID Installer certificate.
- The release process checks the Apple notarization ticket, Gatekeeper assessment and the app and agent signing requirements before publishing an update. The first transition from 0.7.20 may require new Mac approval. macOS controls all permission decisions.
- Private signing keys stay on the maintainer's PC. Test builds have no access to them. The independent Link updater signature, saved pairing and sharing choices stay the same.

## Simpler Advanced and Settings views, build 0.7.20

- Home remains the place to connect and choose the speakers and microphone. Advanced shows keyboard and mouse once, alongside fixed playback. The two tabs contain controls that depend on the direction of sharing.
- More → Settings groups connections, updates, background jobs and storage. Internet options appear only when relevant. Mac Keychain setup appears only when there is a choice to make.
- Existing permissions, device selections and automatic reconnection remain in effect. A saved microphone that follows the mouse can still be changed. This release changes the interface only.

## Shared audio choices, Mac mouse buttons and updates, build 0.7.19

- Choose **Play sound on** and **Use microphone from** on Home. Each selection is independent, updates the linked computer and survives reconnects. System default follows device changes on both Windows and Mac.

- Mac updates keep one rollback ZIP outside Applications. After startup, Link checks and retires older signed backup apps created by its updater. Manually named copies and downloaded files are left alone.

- The Mac handles both halves of a left click in order when controlling Windows. The early motion filter only handles movement. A separate physical release check remains available during a website drag.
- A held button, file preview or website keeps its controller. Isolated pointer corrections no longer add up across an entire session. After release, moving a newly connected mouse can take over again.
- Mac playback uses the shared system mixer without setting the hardware format on an external monitor. System default follows the selected output. An explicit speaker choice stays with that device.
- Link keeps reading the audio stream while speakers open or reconnect. It discards stale audio and retries a stalled output automatically. The microphone and system output selections stay unchanged.

## One keyboard, fixed Mac speakers and tab release, build 0.7.18

- One Keyboard & mouse switch controls both directions for the selected pair. With both owners’ Home permissions, typing follows the active desktop even when the keyboard and mouse are connected to different computers.
- Moving the physical mouse on the receiving computer releases the old controller and keeps the previous pointer hidden. Older versions continue to use their existing handoff messages.
- A Mac and Windows PC can play both computers’ sound on the Mac. Playback stays put through pointer changes. A shared physical microphone defaults to Both computers. Quiet speaker connections can receive idle updates.
- The Mac separates a browser’s synthetic drag cleanup from the physical button release. A held tab opens once on release. Escape, a return through the edge and loss of permission cancel the handoff.
- In an unlocked Mac app with Secure Keyboard Entry, ordinary pointing can continue with typing suspended. System sign-in, lock screens and elevated prompts still require local control.

## Browser tab handoff, build 0.7.17

- Drag a tab or web link through the shared edge and release to open its address in the receiving computer’s default browser. The original stays open. Safari opens when it is the default on the Mac.
- A click-through badge displays the hostname on the receiving computer. Press Esc or cross back to cancel. No page title, cookies, passwords or browser profile are sent separately.
- Recognise a browser tab on either side of a mouse handoff, including a tab being dragged back to the computer with the physical mouse. Keep ordinary window moves, resize edges and text selections local.
- When Edge shortens a loaded page’s address, match the visible text to its full browser URL before handing it over. Preserve the actual scheme, query and fragment.
- Support Safari’s native URL and title format, verified browser tab controls on macOS, and additional Windows browser controls. Use the site link from the address bar when an application does not expose a tab URL.

## Home connections, edge alignment and desktop drops, build 0.7.16

- One Connect action restores the selected computer's Advanced choices. Previously disabled devices stay off. The selected display and sound can resume after an interruption or restart. Mute, Stop, Pause and unpairing take priority.
- Sound retries after long outages and unavailable outputs. Saved speaker choices stay separate from a temporary mouse handoff.

- Keep the height at first contact during small sideways movements while pressing through the edge. A deliberate slide changes the crossing point. Distinguish the hidden pointer's anchor from the edge the pointer left.
- During the first 65 ms near the edge, Windows places the pointer in screen pixels so high pointer speed cannot amplify the arrival. Ignore an abrupt jump from a cursor reset during that short interval.
- A Mac-connected mouse parks on the crossing row or column and discards a matching repositioning event before sending movement. This prevents a top-to-bottom reversal away from the screen centre.
- On the Mac, release directly over the desktop or a recognised Finder folder. Other on-screen releases copy to Desktop. Preserve a genuine button release while the preview starts, including when returning from Windows with a Mac-connected mouse.
- Windows displays a click-through thumbnail or icon beside the pointer during the drop. The preview counter records when Link displays the image.

## Paired signed updates, build 0.7.15

- Check the running build on another paired home computer and request that it update from the official signed release. The Codex tool is `link_update`. Both ends need this receiver.
- Install and reopen when idle, either once or automatically. A download-only preference still waits for Quit unless a separate update is requested. Link checks the signed release twice, keeps a recovery copy and defers the restart during active use.
- Local permissions, a direct home connection and permission to use the receiver's keyboard and mouse are checked again before restart. No screen access is needed. The receiver chooses the source and package.

## Mac cursor ownership, build 0.7.14

- A Mac sending mouse movement keeps its own cursor hidden and stationary, even while the mouse moves left across the PC. Control still returns through the existing edge and pressure rules.
- The Mac agent temporarily takes focus for the handoff and yields it back on return. A stale correction cannot pull the pointer away from its landing point. A lock, lost permission, disconnect or release shortcut ends capture.
- Codex pointer reports use the current OS cursor location. Verification covers forced drift, visibility changes, rapid handbacks, same-mouse file returns and clicks in the middle of the PC.

## Incoming Mac file drags, build 0.7.13

- The Mac draws a thumbnail and a temporary Copy to Desktop target. It receives the actual release point from the linked mouse or the local mouse on a return drag. The previous synthetic press could time out before a preview appeared.
- A supported release starts the copy. Pressing Escape, returning through the edge, a lost session or a blocked desktop cancels the preview. Incoming files are staged privately and existing items keep their names.
- Update the Mac first. A 0.7.12 Windows sender works with this receiver. Mac-to-Windows still uses Finder and the Windows shell.

## Desktop handoffs, build 0.7.12

- Require continued pressure after initial contact in both directions. Park the old cursor, clear resize borders on entry, keep ordinary drags local and restore the cursor on stop.
- Send desktop files and folders either way, including a return on the same physical mouse. Add Finder file promises, previews and collision protection.
- Pass a web address on release and support Safari on the Mac. Add consent-scoped read-only pointer diagnostics to the Codex screen result.
- Add Simplified on Home and in Settings. Respect explicit mic choices, route shared sound with the pointer and keep the manual playback controls.
- Add opt-in verified GitHub updates on Quit. Protocol 0.7.0 remains compatible with existing pairs.

## Windows playback capture and sound status, build 0.7.11 — 18 December 2026

- Windows captures the active playback device’s own shared WASAPI mix. Startup is reported after Windows starts the client. A buffer discontinuity marks a gap and valid samples in the packet are still sent. Silent packets need no audio pointer. A changed or unavailable device triggers bounded retries.
- The sending computer distinguishes an available grant, opening the output, a quiet connection, audible blocks sent and a capture error. No audio level or sample is included in the status.
- A 0.7.10 receiver can stay installed. Update the Windows sender for the capture fix. The microphone, pairing and system default outputs are unchanged.

## Shared viewers, computer sound and Home, Mac and Windows build 0.7.10 — 18 December 2026

- Link and other local viewers such as Evani Live share one picture stream per remote computer. Late joiners start with a key picture. A slow or closing viewer no longer replaces an active one. Update the receiving computer to stop the reconnect loop.
- Share stereo computer sound alongside a screen or send it by itself to a selected paired computer. The Link speaker mute is independent of a studio mix. Sound needs this build on both sides. A picture from an older computer can still be viewed.
- Home has switches and settings cogs for Screen, Computer sound, Share resources, Keyboard & mouse, Clipboard, Microphone and Camera. A saved microphone can be used again with one click. The job switch preserves the existing conditions and applies to paired computers.
- Starting Link does not enable a new picture or computer sound grant. The existing microphone driver, Codex plugin and Link protocol remain compatible.

## Security and Windows keyboard shortcuts, Mac and Windows build 0.7.9 — 18 December 2026

- Updated the locked versions of `serde_json`, `url`, `cookie` and `curve25519-dalek` and their related dependencies. Regenerated the third-party notices for both platforms.
- Settings now shows whether links can cross the internet. **Use same network only** restricts an internet-enabled installation to local paths. Upgrading preserves the owner's connectivity and sharing choices.
- With a Windows keyboard controlling a Mac, Print Screen or Win+Shift+S opens the Mac region selector. The user chooses the area to copy to the Mac clipboard or presses Esc. The shortcut requires an active authorised input session. No new screen or clipboard grant is needed.
- Windows now recognises screenshot and copy/paste keys sent by keyboard utilities without scan codes. Install the update on both computers. The existing microphone driver, Codex plugin and Link protocol remain compatible.

## Mac dictation setup, Mac build 0.7.7 — 18 December 2026

- Show the current Mac input when connecting a shared mic. Offer to use Evani.Link Microphone for Codex dictation and apps that follow the Mac default.
- Only a click in the installed app can change this setting. Switch back restores the same previous input during this session. Nothing switches on launch, disconnect or removal.
- Windows stays at build 0.7.6. The microphone driver, protocol and Codex plugin are unchanged.

## Evani.Link Microphone, app build 0.7.6 — 18 December 2026

- Choose a physical microphone after turning on the sharing switch. Cancel before granting access. A disconnected device stays selected and never falls back to another mic.
- Use one mic on both computers or follow the mouse. Evani.Link remembers the paired source, opens it when a call app asks and releases it after use. Follow mouse gates sound at the source. It needs the virtual mic selected on both sides.
- The Apple silicon app contains the native microphone and its one-time installer. The Windows source includes a capture driver and an installer that accepts a Microsoft-signed package at build time. An unsigned Windows preview can still share a mic and preview a remote mic.
- Temporary previews and persistent calls are separate. No third-party microphone download is required. The protocol and Codex plugin remain at 0.7.0.

## Mac permission recovery, app build 0.7.5 — 17 December 2026

- Home opens even when macOS has lost keyboard and mouse access. Repair the old approval on Home or in Keyboard & mouse without relying on a browser confirmation dialog.
- The app checks the running listener and the installed copy before removing a stale Accessibility entry. A cancelled repair leaves access alone. A completed repair cannot repeat in the same session.
- Packaging checks whether the previous app and agent would recognise the new signing identities. The optional release check rejects an incompatible update. Windows stays at build 0.7.4. The protocol and plugin remain at 0.7.0.

## Sharing on Mac and Windows, app build 0.7.4 — 17 December 2026

- Home shows two computers, a direction and separate keyboard, clipboard, microphone and camera controls. Other features are under More.
- Two Macs, two Windows PCs and mixed pairs can exchange camera video and microphone audio on a direct local link. Open a preview or choose a listening output. Stop each device separately from the active sharing notice.
- Windows 11 includes optional virtual camera setup and source selection by paired ID. Mac call apps use OBS Virtual Camera. Microphone input for call apps uses a separately installed virtual audio cable.
- Mac users with a verified pairing can opt into a single Keychain item. First upgrade can still need both old items. The agent services the macOS main loop while listening for permission changes.
- Revoking an active controller no longer waits on its own lock. Build scripts restore production features after isolated media tests. Link protocol and Codex plugin remain at 0.7.0.

## Mac startup, bundle build 0.7.3 — 17 December 2026

When keyboard sharing was already on, check Accessibility before reading
Keychain. Recheck a late grant without restarting the agent. Restoring a
saved switch no longer repeats an Accessibility prompt. The startup window
shows which of the two Keychain items the agent is reading. Passwords stay
in the macOS dialog. Keeps the 0.7.0 peer protocol and Codex plugin.

## Mac setup, bundle build 0.7.2 — 17 December 2026

Keeps the 0.7.0 peer protocol and Codex plugin. Setup checks the Mac listener
at launch. After an update the owner can repair Evani.Link's Accessibility
entry and approve the installed copy without removing a pairing. A cancelled
Keychain read stops until the owner retries. The Mac build's desktop test uses
temporary keys in memory. Native packaging accepts a signing identity.
The Windows warning distinguishes inbound firewall coverage from an existing link.

## Mac input fix, bundle build 0.7.1 — 17 December 2026

Keeps peer version 0.7.0 for compatibility with the Windows release.
The Mac checks Accessibility before accepting control and retries capture
without another prompt once permission is granted. Keyboard & mouse now
shows the agent's real permission and listener state and both directions
of each pairing. Revoking permission stops input and releases the edge.

## 0.7.0 — 17 December 2026

The first GitHub release includes the MIT license for Evani Link and updated
third-party notices. Its 0.7.0 protocol stays compatible with the local preview.

The Apple silicon build pairs with the Windows release of the same version.
It includes a menu bar app, an optional bundled Codex marketplace and a
local ad hoc signature. Pairing, control and file transfers have a two-way
loopback test. Hardware testing on macOS remains outstanding.

Standalone Codex edition. Adds the Codex permission panel, an authenticated local
MCP client, named computer selection, live screen snapshots, scoped one-step
controls, verified inbox transfers and coordinated jobs. Each receiver opts in
for one paired controller at a time. All machines need the same Link version.

## 0.6.10 — 23 November 2026

**The shared mouse keeps up between a Mac and a PC.** When the receiving computer took longer
to place each pointer move than the 8 ms between them (a busy Mac's window server can), the
moves waited in line and were placed one by one, so the pointer trailed behind the hand by up
to a quarter of a second or more, until the next catch-up. Moves are running totals, so the
receiving computer now folds every move already waiting into one and places it once nothing
else is waiting: no movement is lost, and a click or the start of a drag made between moves
still lands exactly where the hand clicked. On a Mac: after a cursor warp (the pointer coming
back from the PC, or crossing to it) macOS ignored the Mac's own mouse for about a quarter of
a second; the mouse is now attached to the cursor again straight after each warp, and the
quiet time is set to zero. A Mac placing moves no longer asks the window server on every move
where the pointer is, which displays there are and whether the screen is locked (the position
it placed last is remembered, the displays for 250 ms, the lock state for 200 ms for moves
only: key presses and clicks still ask live). The Mac's input thread runs at the highest
interactive priority, and while the shared mouse is in use the program asks macOS not to nap
it. As with every version, both PCs need the same version to link.

## 0.6.9 — 22 November 2026

**On a home network with IPv6 from the internet provider, the screen view, camera,
microphone and shared keyboard and mouse work too.** 0.6.8 stopped "Same network only" from
closing a link that runs over the home router's own IPv6 block, but everything else still
called that link "Direct, internet": the screen view, the camera and the microphone were
refused, and the shared mouse and keyboard used the internet behaviour (the full-screen view
by hotkey, no dragging files across). Now the same rule that keeps the link open decides
these as well: an IPv6 address inside this PC's own home block (the router's /64, on an
adapter that is also on the home router's private IPv4 network) is the home network. It shows
"Direct, same network". Everything 0.6.8 refuses stays refused: another or wider block, VPNs
and tunnels (Teredo, 6to4, NAT64), a PC plugged straight into the provider's line, and every
internet IPv4 address. Addresses outside the internet's normal IPv6 block (2000::/3) never
count now. Every screen, camera and microphone connection still re-checks its own route
every second, and stops when the route leaves the home network. When "Same network only"
refuses or closes a link, the log now says which route it was, which of this PC's adapters
carried it and the exact reason. A refused connection from an unknown computer writes that
detail at most every 10 seconds. Independent security review: VERDICT SAFE. As with every
version, both PCs need the same version to link: until the other PC is updated too, it
shows "update needed".

## 0.6.8 — 22 November 2026

**Two PCs on the same Wi-Fi link again when the home network has IPv6 from the internet
provider.** On such a network every computer also gets an internet-style IPv6 address from
the home router's own block, and the link prefers that route (on a Mac without Local Network
access it is the only one left). "Same network only" counted every such address as the
internet and refused it, so a Mac said "Your other PC isn't on this network" while both were
on the same Wi-Fi. Now an IPv6 address inside this PC's own home block (the router's /64,
on an adapter that is also on the home router's private IPv4 network) counts as this
network. Still refused: another block, a wider one, anything through a VPN or a tunnel
(Teredo, 6to4, NAT64), a PC plugged straight into the provider's line, and every internet
IPv4 address. A Mac's own link-local addresses now match too, but a link-local path counts
only through the adapter it runs on, never a VPN; and on a Mac, ZeroTier and other tunnel
interfaces now count as VPNs (Windows already did). Independent security review: VERDICT
SAFE. Nothing in how two PCs talk to each other changed; as with every version, both PCs
need the same version to link: until the other PC is updated too, it shows "update needed".

## 0.6.7 — 21 November 2026

**A camera Windows won't let in no longer keeps the PC busy.** When the other PC's camera
couldn't be added to this PC's call apps (on the owner's PC, Windows' camera privacy setting
blocked it), Evani.Link tried again at once, about 850 times a second: a whole processor
core, a big log every half minute and a camera message to Evani.App each time. Now the next
try waits 2 seconds, then 4, 8 and so on, at most 5 minutes; once it works, the wait is
forgotten. The first try is still immediate, so a camera that is allowed appears as before.
After camera access is turned back on in Windows, the camera can take up to 5 minutes to
appear. Nothing in how two PCs talk to each other changed; as with every version, both PCs
need the same version to link: until the other PC is updated too, it shows "update needed".

## 0.6.6 — 20 November 2026

**One part for each feature, so one slow part no longer stops the others.** Evani.Link is
split into separate parts for each feature (screen, keyboard and mouse, clipboard, files,
camera and microphone, jobs, project sync), over the home network and the internet alike.
A fault or a slow part in one no longer stops the others, and a stuck feature for one PC
holds up only that feature for that PC. Job messages stay in order when a PC switches
network (home network to internet or back). Nothing in how two PCs talk to each other
changed: the messages, pairing, trust and consent are exactly 0.6.5's, so pairings carry
over. As with every version, both PCs need the same version to link: until the other PC
is updated too, it shows "update needed".

## 0.6.5 — 20 November 2026

**Copy on one PC, paste on the other; drag files across the edge.** The owner's report:
neither worked. Three causes, all fixed.

- **The clipboard goes with the shared keyboard and mouse.** Sharing what is copied was a
  separate switch that started off and that Evani.App never set. It now comes with "Share
  keyboard and mouse" (`clipboard_with_input`, on by default), so "Allow peripherals" is
  the only switch and nothing is asked between the owner's own PCs. So after this update a
  PC that shares its keyboard and mouse shares what is copied too, also where the old
  switch was off. "Share what I copy" switched off by hand (after the update) still means
  off.
- **On Windows, a copy marked private stays where it is.** A password manager marks what
  it copies "don't keep or pass on" (Windows' `ExcludeClipboardContentFromMonitorProcessing`,
  `CanIncludeInClipboardHistory` and `CanUploadToCloudClipboard`, and the older
  `Clipboard Viewer Ignore`). Evani.Link never reads such a copy, so a password copied on
  one PC is not put on the other PC's clipboard (from where that PC's clipboard history or
  cloud clipboard could have kept it). Asking "is it private?" and reading the copy are
  one look at the clipboard, which stays open for both: a program still writing its copy
  is waited for, and no other copy can slip in between. Only a clear "yes, keep and pass
  on" from the program counts as that; anything unclear is kept private. The "why it
  didn't come over" line says it was kept private, with nothing of the copy in it. Found by
  the independent review. (A Mac has no such check yet: `docs/drag-followups.md`.)
- **A copy is known and taken at once.** Windows tells Evani.Link of every copy (no more
  looking every quarter second and waiting for it to settle), the other PC is told before
  the copy is even read, and it takes it straight away instead of only when the pointer
  crosses. Both PCs keep one shared order of copies, so the newest wins whatever their
  clocks say. Ctrl+V on a PC being controlled waits for a copy that is still on its way.
- **Text keeps its formatting** (HTML and RTF beside the plain text); **pictures** arrive
  as PNG and as a bitmap for programs that take only bitmaps.
- **Copied files** appear on the other PC's clipboard at once as a promise: names and
  sizes, each file read over the link as it is pasted, with File Explorer's own progress
  window and no size limit. Up to 512 MB they are also brought over whole in the
  background after the pointer crosses, for programs that take only real files. Files a
  program hands out one by one (a mail's attachment, files inside a zip folder) are saved
  first and then carried the same way.
- **The file drag is fixed.** On the PC the files go to, the small window the drag starts
  on was closed before the drag began, so Windows never told the drag that the button was
  let go and nothing was dropped. It now stays until the drop. A drop on nothing goes to
  that PC's Downloads folder, and both PCs say so. (A name that is already there is left
  to Windows' own copy, which asks Replace or Skip; picking a free name first is a
  follow-up, `docs/drag-followups.md`.)
- **A lost link ends a copy at once** (a paste or a drag), and it is said on screen,
  instead of the copy hanging until a time limit. A promise on the clipboard works again
  when the link is back.
- **Why it didn't come over**: `GET /v1/clipboard` has `why`, and `GET /v1/input` has
  `sharing_copies` (the effective state).
- Everything Evani.Link puts on the clipboard carries its own mark and is never announced
  back. Log lines hold only the kind and size of a copy, never content or a file's name.
- The Windows build no longer uses `arboard` (it stays for macOS).
- **Evani.Link's own window:** "Stop it now" and "Bring my mouse and keyboard back" on
  the Keyboard & mouse tab did nothing since 0.5.2 (a name clash in the page's code); they
  work again. "Share what I copy" shows the effective state and, below it, why the last
  copy didn't come over.
- **A restart on a busy PC no longer loses paired computers.** Under heavy load Windows'
  Credential Manager can answer "no entry" for a moment for a secret that is there, and
  Evani.Link believed it at once: a restarted agent made itself a new device key (its
  partner then refused it as unknown), or called its own paired list "changed outside
  Evani.Link" and came up with no pairings. A secret this PC is known to have made is now
  looked for again for about 26 seconds before that is believed, and a key that stays away
  is never written over (`API.md`, `pairings_refused`). Found by this release's own tests
  on a busy PC.
- Evani.Link now checks its saved keys really stick when Windows' password store is busy,
  so a restart no longer loses pairings.
- Checks: the link-input tests: unit; loopback; and on a hidden desktop with the real
  Windows clipboard and shell, two input services with text there to paste within a second
  both ways, copied files pasted whole from another program, and a copy marked private
  that never reaches the other one. By hand before a release:
  a file of more than 1 GiB, hashed at both ends
  (`cargo test -p link-input -- --ignored a_file_over_a_gigabyte`), and
  `node link/scripts/sandbox-input-test.mjs` (a real mouse and keyboard, File Explorer and
  clipboard inside Windows Sandbox: the drags, and Ctrl+V of copied files).
  `node link/scripts/ui-check.mjs input` for the window.

## 0.6.4 — 19 November 2026

**"Allow peripherals"**: one switch per paired PC lends it this PC's keyboard and mouse,
screen, camera and microphone together (`API.md` sections 10–12). Evani.App keeps the two
PCs' switches the same and shows a notice on both. Streams start only when someone views or
uses them.

- **One switch per PC** (`GET`/`PUT /v1/peripherals`, `peripherals` event), remembered in
  `peripherals.json`, so it holds from the agent's start. A file that can't be read or trusted
  is off for every PC until it is set again (kept as `peripherals.json.damaged`). On ticks the
  PC in Keyboard & mouse and lends it the screen, camera and microphone; Off unticks it and ends
  each of its streams at once, and no other switch lets it back in while it stays off.
- **Nothing is widened by the update**: a PC the switch hasn't been set for keeps today's
  keyboard and mouse and "Share this screen" behaviour and gets no camera or microphone. A PC on
  another Evani.Link version shows `update_needed` and is lent nothing.
- **Camera sharing** (Windows 11; new in this version): the other PC's camera appears as
  "<PC name> camera" in ordinary call apps, home network only, 1280 x 720 at 30 a second. It
  follows the switch from the start (no question per use); `PUT /v1/camera` false is the lending
  PC's Stop. The camera opens only while a call app uses it; Windows' camera privacy settings
  stay in charge. The camera component (`evani-link-camera.dll`, adapted from VCamSample, MIT)
  has its own version, so Windows' administrator OK is asked again only when the component
  itself changes, not with every Evani.Link update. Its pictures are H.264 from the lending
  PC's graphics card, decoded by Windows' own Media Foundation decoder (on the graphics card
  where it can); without either, JPEG pictures (picture mode) decoded by Windows' own image
  decoder. No video library of Evani.Link's own.
- **Microphone sharing inside Evani.App** (no driver): `GET`/`PUT /v1/mic`,
  `GET /v1/mic/sources/{id}/stream` (48 kHz mono, 16-bit, 20 ms records), `mic` event. Home
  network only, on a connection of its own (`evani-link-audio/1`, stream kind `Audio` = 9,
  added last); the microphone opens only while someone listens, several readers here share one
  feed, and Windows' microphone privacy settings stay in charge. Other apps (Teams, Zoom) don't
  see it as a microphone. Capture through cpal (Apache-2.0).
- `GET /v1/screen/share` keeps `sharing` as the owner's own "Share this screen"; the PCs the
  switch is on for see the screen either way.

## 0.6.3 — 19 November 2026

**Screen video is made only on the graphics card; otherwise picture mode.** The built-in
software video encoder (Cisco's OpenH264, built from source) is gone, with its credit.

- **Video only from the graphics card's own encoder**: NVIDIA's, called directly, or any
  card's (NVIDIA, AMD, Intel Quick Sync) through Windows' Media Foundation, hardware
  encoders only. The log names the encoder a watch uses ("screen: capturing with …").
- **Picture mode**: a PC whose card has no video encoder, or whose encoder doesn't open,
  shares its screen as pictures (JPEG, up to 1920 × 1080 at 30 a second) instead of video.
  It offers only pictures (`codecs` `["jpeg"]`), so every viewer, older ones too, shows it.
- **An encoder that stops part way** (a driver reset, three failed pictures in a row)
  restarts that watch by itself, in picture mode, on the same open stream; the PC stays in
  picture mode for a minute, then tries the card again for new watches.
- **The screen card says so**: `GET /v1/screen/share` (and the `screen_share` event) has
  a new `picture_mode` line while the PC is in picture mode, "Using picture mode: this
  computer has no video chip support" (or "… this computer's video chip stopped for a
  moment"). The
  tray's Screens tab shows it under Picture quality.
- Nothing changed on the wire: older PCs watch and are watched as before.
- `openh264` and `openh264-sys2` left `Cargo.lock`; their rows left `CREDITS.md`,
  `notices/non-crate-components.md` and the generated notices, and
  `third-party/openh264/` is gone. The About page no longer mentions OpenH264.

## 0.6.2 — 18 November 2026

**"Same network only" is now the default**, and it fails safe. Fixes from the independent
review of 0.6.1 (Evani.App's pin review, M1 and S1–S6).

- **The default is "Same network only"** (`link_scope` `local`) for new installs and for PCs
  that saved settings before 0.6.2. One exception, so the owner's private two-PC relay trial
  keeps working: a PC whose saved settings use its own introductions server (`own`) moves once
  to an explicit "Over the internet". Either way the settings file is written once, with
  `settings_version` 2, and from then on it is the owner's own choice.
- **A settings file that can't be read or trusted counts as "Same network only"**: missing
  rights, a damaged or cut-short file, or a value this version doesn't know (in any field).
  The file is left exactly as it is, the status says so (`settings_refused`), and no change is
  saved over it until the owner chooses Same network only or Over the internet again (the old
  file is then kept as `link-settings.json.damaged`).
- **Choosing "Same network only" closes the ways in from the internet at once**: the router's
  port mapping is released right away and the links start again without a relay connection,
  port mapping or introductions, without restarting Evani.Link. Links on the home network come
  back by themselves within a few seconds.
- **App messages on a channel no app on this PC reads** are capped at 64 messages or 1 MiB per
  channel (refused as `not_read_here`; the other PC keeps them and tries again), until this
  PC's app reads, acknowledges or sends on that channel.
- The test-only switch that changes what the "Same network only" guard sees is compiled only
  into tests (link-core feature `test-hooks`), never into a shipped program; a test checks
  every shipped program's features.
- Iroh patch (`vendor/iroh/EVANI-PATCH.md`, item 4): `Endpoint::release_port_mapping`.

## 0.6.1 — 18 November 2026

Settings now has one clear choice: **"Same network only"** or **"Over the internet"**.
"Over the internet" stays the default, for new and existing installs, so nothing changes
until you pick "Same network only".

- **Same network only** (`PUT /v1/settings {"link_scope":"local"}`; `API.md`
  `GET /v1/settings`): the two PCs link only when both are on this PC's own network. The
  link itself refuses, on both PCs, any path through a relay, any direct path over the
  internet, and any address outside this PC's own networks (another subnet, or one reached
  through a VPN). Introductions, your own relay, port mapping and the internet full-screen
  view are off too, and pairing works only with a PC on this network.
- **A link that leaves the home network is dropped**, not kept: if its path moves to a relay
  or the internet while it is up, it closes within about a tenth of a second, and it links
  again by itself once both PCs are back on the same network.
- **Plain status**: the PC says "Same network only: the other PC is not on this network.";
  the other PC says "Same network only is on at the other PC, and this PC is not on its
  network." New refusal code `not_on_this_network` and path reason `not_on_this_network`.
- Changing the choice works at once. Going back to "Over the internet" brings relays, port
  mapping and introductions back at the next start of Evani.Link.
- Before 0.6.1, the "Home network" choice under shared keyboard and mouse only changed how
  a link was counted; it never refused an internet path. It still does only that.
- Third-party notices now ship in the installer's `licences\` folder and show in the tray's
  About page.

## 0.6.0 — 18 November 2026

Evani.App on two paired PCs can now send each other messages and files through
Evani.Link, for its "Sync with…" (one project on two PCs). Both PCs need 0.6.0. New
routes, nothing removed (API 1 stays). Checked by an independent security review before
release (`docs/SECURITY-REVIEW-0.6.0.md`); everything it found is fixed below.

- **App messages** (`POST /v1/app/messages`, `GET /v1/app/messages`, `POST
  /v1/app/messages/ack`, event `app_message`; `API.md` section 9): small messages (up to
  256 KiB each) kept on disk before the answer, delivered in the order sent, at least once
  and never twice, and kept while the other PC is away; it gets them when it is back.
  `wait_ms` holds an empty answer up to 25 s, so Evani.App needs no polling.
- **App files** (`PUT /v1/app/files/expected/{id}`, `POST /v1/app/files`,
  `GET /v1/app/files`, `DELETE /v1/app/files/{id}`, event `app_file`): one file up to
  4 GiB on the transfer engine (checked chunks, resumes after a drop or a restart). The
  receiving PC takes a file only when its Evani.App said it expects exactly that file
  (sender, size, SHA-256); anything else is refused before a byte moves. The receiving
  Evani.Link names the place itself and checks the SHA-256 before it moves the file in.
- **Only paired PCs, only on a ready link** (direct, or your own relay), and the sender is
  always the link's own key, never something the other PC wrote. Evani.Link never reads,
  runs or logs what is in a message or a file; its record says only how many. "Open to
  jobs" is not needed. Removing a pairing deletes everything of that PC; the "Keep results
  for" days apply.
- **Defences**: channel, ID and file names from a strict list of characters (no folders,
  drives, links, junctions or Windows device names), size limits on every message and file,
  quotas per channel and for the whole PC, the 1 GiB free-disk reserve, a rate limit per
  PC (slowed, never dropped), repeats dropped by ID.
- **A token for Evani.App's sync only**: `api-token-app` beside `api-token` may use the app
  routes, status, the paired list and events, nothing else.
- The integration note (`INTEGRATE-JOBS-AND-DRAG.md`, Part D) says which of its "Run on
  <PC>" gaps the app channel covers.
- **Security review fixes** (`docs/SECURITY-REVIEW-0.6.0.md`):
  - An acknowledgement with the largest possible number no longer loses the messages
    that arrive after it (they vanished at the next restart) (M1).
  - A file sent to the other PC is exactly the file whose SHA-256 the app gave: if it is
    changed, swapped or replaced by a link after it was posted, it fails as
    `source_changed` before a byte leaves, and the out-folder check runs again before
    every send (M2).
  - At most 8 `GET /v1/app/messages` are held at once; more answer at once, so held reads
    can never take all of the API's connections (S1).
  - A paired PC may open at most 8 of the 16 channels here and fill at most 768 MiB of
    inboxes, so it can't stop this PC's own app from sending (S2).
  - One transfer at a time takes an expected file; another is told "busy" (S3).
  - Leftover partial files nothing needs any more are removed after an hour (S4), and
    checking a large received file no longer holds up the transfer events (S5).
  - Withdrawing an expectation also stops a file already arriving for it (S6), and a
    message from a PC being unpaired is never kept after its messages were deleted (S7).
  - Two plain sentences had a run of spaces in them ("…refused it before
    anything was sent", "another copy is running") (S8).

## 0.5.3 — 18 November 2026

The programs now start on a clean Windows, and a hotkey shows another PC full screen on
the monitor you're looking at, at home too. A screen watch survives link blips, the
firewall check sees the network Windows is really on, and jobs sent through the API are no
longer cut off after 5 minutes. Both PCs need 0.5.3 for the screen features.

- **Alt+Shift+1 shows the first other PC full screen, at home too** (the owner's
  request): Alt+Shift+1 for the first paired PC, Alt+Shift+2 for the next, and so on.
  The other PC's screen covers **the monitor the pointer is on**; on a PC with two or
  more screens only that one switches and the others keep showing this PC, on a laptop
  its one screen does. This PC's mouse and keyboard drive the other PC. The same hotkey
  again comes back (the pointer goes back where it was), another PC's hotkey goes
  straight to that PC, and Ctrl+Alt+Esc still works. At home the pointer still crosses
  the shared edge as before; the hotkey is an extra way in. Every PC's hotkey can be
  changed in Keyboard & mouse and is kept after a restart; this PC no longer has a
  "back" hotkey of its own by default (it can be set). Hotkeys a PC was given by hand
  in 0.5.0-0.5.2 are kept; the defaults change from Ctrl+Shift+2 ... to Alt+Shift+1 ....
- **Alt+Shift doesn't switch the keyboard language.** Windows switches the input
  language when Alt+Shift are let go with no other key in between, and the hotkey's
  digit is kept from the program in front. Evani.Link now presses an unused key
  (Windows' virtual key 0xE8, which nothing reacts to) the moment it keeps a switch
  hotkey back, here and, coming back, on the other PC, so neither PC switches its
  language, its keyboard layout (Ctrl+Shift) or opens a menu bar (Alt). Hotkeys match
  exact modifiers as Windows sees them, so AltGr (Ctrl+Alt) never sets one off and
  AltGr characters type as before. Settings has a note in case a PC still switches.
- **In the view, the other PC's pointer stays on the screen shown** (its main one) and
  its edge gives nothing back; it shows its screen to this PC even with "Share this
  screen" off, on the home network's fast picture connection too. Closing the view lets
  go of every key and button held on the other PC.
- **For Evani.App**: the local API gains `POST /v1/input/view` (open a PC's view on a
  chosen monitor) and `DELETE /v1/input/view` (close it), and `remote_view` in
  `GET /v1/input` now says which monitor to cover and which picture stream to show
  (`link/docs/API.md` 7.y). The hotkeys stay in the agent.
- Both PCs need 0.5.3 for all of this; with an older PC on the other end the hotkey
  still opens the view, but that PC's edge can hand the pointer back, and at home its
  "Share this screen" must be on. **Not in this version**: picking another of the
  other PC's monitors (its main one is shown).
- **Fix: a screen watch no longer ends for good when the link blips** (the owner's repeated
  drops on 18 November: the picture stopped while the mouse still worked; one watch ended
  after 27 minutes). Cause: a link that was not "Ready" for a moment (reconnecting, shaking
  hands, no direct path yet) was refused as `NotSameNetwork`, which viewers treat as final.
  - New retryable answer **`link_not_ready`** (409, with `retry_after_ms`, API.md sections 2
    and 6) for every not-ready state. `NotSameNetwork` is now only for a real mismatch (the
    link is Ready on a relay, or the screen connection goes over the internet).
  - The sharing computer waits up to 5 s for a link that is only reconnecting before it
    refuses. A watch that is running keeps trying for 30 s: network drops, a not-ready link,
    an encoder restart, a change of picture quality and a change of path (direct to relay)
    all give `stalled` (now with `reason`, `retrying`, `waited_ms`, `gives_up_in_ms`) and then
    `resumed`, on the same stream. A sharing side that keeps ending the pictures within 3 s
    of starting them (5 times in a row) still stops, so a real fault doesn't loop.
  - The tray's Screens view and full-screen view show "Reconnecting…" and ask again by
    themselves (Screens for up to 30 s, the full-screen view for as long as it is open).
  - The log shows each transition with counts and reasons only.
- **Fix: every Evani.Link program failed on a Windows that had never had the Visual C++
  runtime installed** (error `0xC0000135`, "VCRUNTIME140.dll was not found"). Our setup
  never installed it. Found by Evani.App's helper in Windows Sandbox on 0.4.1 (agent, CLI
  and firewall helper). The programs now carry the C runtime inside the `.exe`
  (`-C target-feature=+crt-static`, set for the Windows target in
  `link/.cargo/config.toml`), so they import only DLLs that ship with Windows. Checked
  on the 0.5.2 sources with `dumpbin /dependents` on release builds of all six programs
  (agent, CLI, firewall helper, tray, updater, job host): `VCRUNTIME140.dll`,
  `MSVCP140.dll` and `api-ms-win-crt-*.dll` are gone from every one.
  - The tray (Tauri) needed one more change: Tauri's build step by default links the C++
    runtime in but keeps the Universal CRT as a DLL import, which would have undone the
    flag for that program. `link-tray/build.rs` turns that off.
  - The programs are a little larger (the runtime is inside them). If you build with the
    `RUSTFLAGS` environment variable set, include `-C target-feature=+crt-static`, because
    that variable replaces the config file's setting.
- **Fix: the firewall check was fooled by two things, and the owner's 19-hour link outage
  (17-18 Nov 2026) came from the second.** Windows called the network "MadHouse" Public,
  and the agent's rule covered only Private and Domain, so Windows dropped every incoming
  packet, yet the check said all was well.
  - *Wrapped path:* `netsh` wraps a long `Program:` path (the built-in agent's is 83
    characters) onto a second line; the old text check compared a broken string and
    reported "a different copy" although the rule named this exact program. The check now
    asks PowerShell (`Get-NetFirewallRule`, `Get-NetFirewallApplicationFilter`,
    `Get-NetConnectionProfile`) for structured JSON, and when PowerShell can't run it falls
    back to `netsh`, joining wrapped lines and comparing paths case-insensitively and
    normalised. The pure part is `link-core/src/firewall_rules.rs`, tested on captured
    output.
  - *Profiles:* the check now reads the network profile Windows has the computer on
    (Public, Private or Domain; Windows' own WSL and Hyper-V networks are ignored) and what
    the rules for this program cover. A rule that doesn't cover the active profile is
    "blocked on this network". It says so plainly: "your network is set to Public, but
    Evani.Link's firewall rule covers only Private and Domain, so Windows blocks your other
    computers from reaching this one on this network." The agent asks again every five
    minutes, so a change of network is noticed.
  - *Status and diagnostics:* the status route's `firewall.state` gains
    `blocked_on_network` (with `fix_available: true`), and `firewall` gains
    `active_networks` and `covered_networks` (profile names; empty when unknown, and
    absent from older agents). The same sentence is in the diagnostics. `evani-link
    firewall` prints `RESULT role=firewall status=... active=... covered=...`.
  - *Fix firewall, Public networks:* `evani-link-firewall add --public-local` adds a second
    rule, "Evani.Link agent (incoming, Public network, local subnet only)": the Public
    profile only, and only the local subnet may reach the program. It runs only when the
    owner clicks Fix firewall (one Windows Yes); plain `add` never widens anything to
    Public by itself, and tells the owner to use `--public-local` instead. `remove` takes
    both rules away. `add` no longer reads the rule's text to decide "already there", so
    the wrapped-path bug is gone from the helper too.
- **Keyboard and mouse watch: Windows dropping the hooks is noticed sooner and counted.**
  Windows removes a low-level hook that answers too slowly (`LowLevelHooksTimeout`) without
  a word, which happened while the PC was overloaded. The watchdog already re-installed
  the hooks when real input was newer than anything they had seen; it now looks every
  250 ms (was 1 s) and acts after 0.9 s of unseen input (was 1.5 s), so a dropped watch is
  back in about 1.2 s of the next key or mouse move (was up to 2.5 s). The hook procedures
  were checked: they only read two flags, queue the event and pass it on. Each drop is
  counted (never what was typed) and shown in the diagnostics: "The keyboard and mouse
  watch was dropped by Windows N time(s): put back X, couldn't be put back Y."

- **Fix: a job sent through the API or the command line was stopped after 5 minutes**
  (`timeout`), so a long Blender render could never finish. Found while writing the
  integration note for Evani.App (`docs/INTEGRATE-JOBS-AND-DRAG.md`, B.9 item 1). The
  request to send a job (`POST /v1/jobs`) now takes three optional numbers:
  `time_limit_secs` (how long the job may run), `expected_secs` (a guess, 3 times it plus
  5 minutes becomes the limit when no limit is given) and `expected_result_bytes` (how big
  the result will be, so the other PC reserves room and checks its disk before it says
  yes; before, a result bigger than the inputs + 256 MiB stopped the job mid-run).
  - **Defaults:** with none of them, the job gets **its job type's own default**
    (`blender.render` 12 hours, `selftest.hash` 6 hours, anything else 1 hour) instead of
    5 minutes. Cancel works at any time. Old callers send none of the fields and keep
    working; their jobs just aren't cut off at 5 minutes any more.
  - **The receiving PC keeps a ceiling:** whatever a paired PC asks (or a job type's
    default says), a job runs for **24 hours of run time at most** (paused and asleep time
    is not counted). The API refuses a longer limit with a plain sentence. The owner's
    settings still cap memory, graphics memory and "Disk space for jobs, at most" as
    before; a result size above the disk setting is declined up front.
  - Not changed: the owner's "open to jobs" settings and the job's other limits
    (memory, graphics memory, disk) can't be raised through the API.
- **Security: three hardening fixes from Evani.App's review of 0.5.2** (18 November 2026;
  none was a way in for a computer that isn't paired):
  - *A paired computer could place itself next to this one.* The shared arrangement
    (which edge another PC sits on) was taken from any paired PC, ticked or not, so an
    unticked PC could pick the edge the pointer crosses through. This PC now uses a
    placement only from a computer its owner has ticked (it still learns that computer's
    monitors), and swaps again the moment a computer is ticked.
  - *No file drag over the internet was enforced only by the sending PC.* The PC a drag
    lands on now refuses the drag, its list and its files itself while the link runs over
    the internet.
  - *A drag taken back stayed readable for 10 minutes.* A drag that goes back across the
    edge with the button still down was never dropped, and what it offered is now gone
    from this PC at once. After a drop it is kept only as long as the copy on the other PC
    keeps reading (90 s without a read), not 10 minutes.
- **Internal:** the process test of the start-up entry no longer lets the agent start the tray
  program (a workspace build leaves it next to the agent, and the tray started the stopped
  agent again). Test hook `EVANI_LINK_TEST_NO_TRAY`; nothing changes for owners.

## 0.5.2 — 17 November 2026

The fix for the owner's whole-screen freezes (10-151 s, sound and input still going),
plus the draggable PC layout. Install it on both computers. The input messages are
unchanged apart from the new layout message, which older PCs ignore, so 0.5.1 and 0.5.2
still work together (the layout is only shared when both have 0.5.2).

- **Evani.Link can no longer freeze the screen on a busy PC.** A recording of a 31 s
  freeze showed the screen's compositor (DWM) waiting on the page process of Evani.Link's
  own hidden tray window. WebView2 puts the page of a hidden window at idle priority with
  Windows' efficiency mode on, and while builds and AI models kept every core busy that
  process got a few microseconds every 1.6-4.2 s, so the whole screen waited for it.
  Root cause and the 5 Whys: `docs/FREEZE-2026-11.md`. Now:
  - The tray's windows start their WebView2 with page backgrounding off, so their page
    processes stay at normal priority and out of efficiency mode, hidden or not. All the
    windows share one new data folder (`%LOCALAPPDATA%\app.evani.link\webview`); the
    old one is no longer used (cards you closed with "Dismiss" may show once more).
  - A guard in the tray brings any of its WebView2 processes that sinks to a lower
    priority or into efficiency mode straight back (it looks five times a second) and
    notes it in `logs\tray.log`.
  - The agent and the tray never run in efficiency mode. The keyboard and mouse thread
    runs time-critical; the window-move, session-window, drag and screen-capture threads
    at highest priority; the tray's window thread above normal; none in efficiency mode.
  - Hidden windows tell their page they're hidden, so it stops drawing and slows down.
  - A watchdog writes a line to the agent's log or `logs\tray.log` when one of those
    threads or a page answers more than 250 ms late (only how late, never what was
    typed or shown). `EVANI_LINK_QOS=off` turns the new tuning and the guard off.
  - Stress test (one core filled with below-normal busy loops, the page process slowed
    the way the recording showed): before, the hidden page answered none of about 150
    pings in 15 s and the tray took 27 s to start; after, the guard had it back at full
    speed in 0.3 s, it answered in 1.7 ms (99% within 9 ms, worst 15 ms) and the tray
    started in 1.9 s. A thread like the keyboard-and-mouse one, on a full core: worst 496 ms
    before, 3.4 ms after.
- **Where your PCs sit, as monitors you drag** (Keyboard & mouse tab): this PC and each
  paired PC are drawn as monitors (screen, bezel and stand) in the shape of their real
  screens (16:9 until a PC's screen is known), with the full name inside, larger, and
  never cut off. Drag a PC with the mouse or a finger to the side of this screen it sits
  on, or under the box for "not next to this PC"; dropping saves. With the keyboard,
  select a PC and press an arrow key (the list's side boxes still work too).
- **One arrangement for both PCs**: every save is stamped with the time and the PC that
  made it, and the panel says "Last saved today at 21:04 on STUDIO-LAPTOP". When two
  PCs link up, and after every save while linked, they swap arrangements and both keep
  the newest save, mirrored (Desk to the right of Laptop means Laptop to the left of
  Desk), so both show the same picture and the same "last saved" line. Newest means the
  higher save number first, then the later time, then the PC's ID, so a PC with a wrong
  clock can't win with an old save. Both PCs need 0.5.2 for this; with an older
  Evani.Link on the other PC nothing is swapped and everything else works as before.
  Who may use a PC (the tick) is never swapped.

- **Two copies of Evani.Link can no longer share one identity on a PC.** Evani.App
  already includes Evani.Link, and it uses the same settings folder as this stand-alone
  one. A second agent on a folder already in use still refuses to start (now also when
  the other one runs in another Windows sign-in session of the same user, such as Remote
  Desktop), and its log line says which version and program holds the folder.
  - The setup no longer stops or replaces Evani.App's own Evani.Link. If one is running
    with your settings, the setup stops with "Evani.App already includes Evani.Link on
    this PC; you don't need this installer." and changes nothing; if Evani.App is only
    installed, it asks first ("No" is the default).
  - `evani-link agent stop` and `agent uninstall` leave another copy's agent running, and
    `uninstall --purge` keeps the settings folder and key while another copy uses them.
    The uninstaller does the same.

## 0.5.1 — 17 November 2026

0.5.0 plus the fix for the owner's report that the PC's own mouse stopped working after an
administrator prompt. Install it on both computers; the input messages between the
computers are unchanged, so 0.5.0 and 0.5.1 still work together.

- **The PC's own mouse and keyboard keep working after an administrator prompt.**
  Windows hides all input from Evani.Link while an administrator (UAC) prompt, the lock
  screen or Ctrl+Alt+Delete is showing. Evani.Link used to carry on afterwards as if
  nothing had happened, so it could keep swallowing the PC's own mouse (as if it were
  still on the other computer), think keys were still held, and send the pointer
  jumping. Now it notices every switch to and from those screens (Windows' own switch
  event, and a look four times a second):
  - **When a prompt comes up on a computer, its own mouse and keyboard come back to
    it** at once, so the prompt can be answered there; the other computer lets go of
    every key and button. The tray's status line and tooltip say which computer's own
    mouse and keyboard to answer it with.
  - **Back on the desktop, everything is resynced**: nothing is swallowed, keys held
    before the prompt are forgotten, and the edges wait a moment so a pointer resting
    on one doesn't cross by itself.
  - **On the computer being controlled**, a prompt ends the control as before, now with
    the message "… is showing an administrator prompt" (it used to say "locked"), and
    the key releases Windows threw away while it was up are sent again once the desktop
    is back, so nothing stays held.
  - A controlled computer that stops hearing from the other one now tells it, so the
    other computer takes its own mouse back instead of swallowing it for nothing.
  - The pointer's movement while on the other computer is measured from where the
    pointer really is, so input that went past Evani.Link (an elevated window under the
    pointer) no longer makes it jump.
  - The watch no longer mistakes a prompt for Windows dropping it (the log used to say
    "Windows had dropped the keyboard and mouse watch" every 3 seconds during a prompt),
    and it can start again after Windows really does drop it.
- Still the same limits, now written down: the other computer's mouse and keyboard
  can't click or type into an administrator prompt, or into windows of programs running
  as administrator. Use the computer's own mouse and keyboard for those.
- **Internet windows checked at 700, 1280 and 2560 px**: the full-screen view of another
  PC and the small "file drag is off" notice scale their text with the screen, so they
  stay readable on a wide monitor. The notice's padding is trimmed so four lines of text
  fit its 104 px window.
- **Keyboard & mouse tab**: a heading next to a switch or button (for example "Share what
  I copy" with its On/Off) now takes the free width, so the switch stays at the right
  instead of dropping under a long text. The "Where your PCs sit" picture no longer
  keeps empty rows above and below when no PC sits there. The hotkey fields fit at all
  three widths.


## 0.5.0 — 17 November 2026

0.4.2 plus an internet mode. Both computers need 0.5.0.

- **Home network or internet, per computer**: Evani.Link now tells, from the live
  connection, whether each paired computer is linked on the home network (a direct
  path in a private address range) or over the internet (a direct path through the
  routers). The tray menu says "Home network" or "Internet" next to each computer,
  and so does the Keyboard & mouse tab. It is still peer to peer: the introductions
  server only introduces, and pictures, keys, copies and files go only over the
  direct path, as before. A relayed link carries none of them.
- **Use the other PC full screen over the internet**: press Ctrl+Shift+2 (the first
  paired PC; Ctrl+Shift+3 the next, and so on) and its screen opens full screen on
  this PC, with this mouse and keyboard driving it. Press the same hotkey again, or
  this PC's own Ctrl+Shift+1, to come back; Ctrl+Alt+Esc still works too. Pressing
  another PC's hotkey goes straight to that one. Each hotkey can be changed in the
  Keyboard & mouse tab and is kept after a restart. The hotkeys use Ctrl+Shift, so
  AltGr (Ctrl+Alt) on a Danish or German keyboard never sets one off, and the app in
  front never sees them. The other PC must have "Share keyboard and mouse" on and
  "Let <this PC> use this PC" ticked, as before; while it is used this way it shows
  its screen to that PC only, even with "Share this screen" off, and lists it as
  watching.
- **Over the internet the pointer doesn't cross the screen edge** (in either
  direction), and a short line says to use the hotkey instead.
- **Dragging files across is off over the internet**: dragging files to the edge
  towards an internet PC shows a small notice in the corner of the screen ("Dragging
  files to ... is off while it's linked over the internet. Copy them here and paste
  them on ... instead.") and nothing is copied.
- **Copy and paste carries files both ways**: text, pictures and now files copied
  on the other PC come back with you when you return (by the hotkey or across the
  edge at home), up to 512 MB, through the link's own transfer engine; they reach
  the clipboard only when every file is complete. Bigger copies still use Paste from.
- **Screen sharing over the internet**: "Share this screen" now also works with a PC
  linked over the internet on a direct path (up to 1080p at 30 pictures a second in
  the full-screen view), on the link's own stream.
- **Settings**: Keyboard & mouse has a new "Over the internet" card: this PC's own
  hotkey, each PC's hotkey, and "How the link counts" (find out from the connection,
  the default; always the home network; or always the internet).
- For tests, `EVANI_LINK_TEST_PATH=internet` makes every direct link count as the
  internet, so the internet mode is checked on one PC.
- **Not in this version**: connecting only on demand when many PCs are linked over
  the internet. Links stay up as before; the next step is to keep an internet link
  only while it is used for a screen or a job (see BUILD-PLAN).

## 0.4.2 — 16 November 2026

0.4.1 plus file drag and Snap. Both computers need 0.4.2 for file drag.

- **Drag files to the other PC**: drag files or folders from File Explorer across the
  shared edge and drop them on the other PC: they are copied there. Windows' own copy
  window shows progress and asks about files that already exist. Big files (over 4 GB)
  work. The dragged item's own picture follows the pointer. Esc, the right button,
  moving back across the edge, or dropping where files can't go copies nothing, and
  leaves no half files. Dropping on a program running as administrator says why it
  can't work. Windows to Windows for now; a Mac doesn't take part yet.
- **Cancelling a drag is cleaner** (ideas from the owner's own file drag in his Deskflow
  fork, redone here): a read that fails mid-copy counts as a cancel, so Windows stops
  quietly and removes its partial file; the right button cancels; a cancel from the
  other PC wakes the drag at once; the drag on this PC ends with the button going up
  over Evani.Link's own small window instead of an Esc the program in front could see;
  a copy counts as done only when the receiving program says it took the files; and
  the start of a drag waits up to 5 seconds for a slow PC.
- **Snap works at the shared edge**: while you move or resize a window with the mouse,
  the pointer stays on this PC, so dragging a window to the edge snaps it as Windows
  normally does. Crossing works again as soon as you let go. Other drags (selecting
  text, say) still cross.
- The files' contents are read only while the other PC copies them, over the paired
  link; only names and sizes travel first, never where they are on this PC. Logs keep
  counts and sizes only.
- **Credits**: shared keyboard and mouse and file drag are our own work, built on
  Microsoft's documented Windows APIs; the MyKVM credit line and its licence copy are
  gone, as none of its code is used.

## 0.4.1 — 16 November 2026

0.4.0 plus fixes from the owner's two-laptop test of shared keyboard and mouse (both
computers Danish). Both computers must run 0.4.1. The input messages between the
computers are unchanged.

- **AltGr works on the other computer**: AltGr+2 types @, AltGr+7 {, AltGr+E €, AltGr+<
  \ and so on, as the other computer's own layout types them, with nothing left held
  down afterwards. Ctrl+Alt+Esc still takes the mouse back; AltGr+Esc doesn't.
  AltGr+Delete is never sent, like Ctrl+Alt+Delete.
- **Right Shift** is no longer lost when Windows reports it as an extended key
  (Shift+. now types : on the other computer with either Shift).
- **Coming back puts the pointer on the edge it left from**, at the same height, even
  after moving the other computer in the arranger while linked (it came back on the
  opposite edge).
- **No more orange banner** on the computer being used: the tray's status line and
  tooltip say who is using it and how to stop it, and the tray menu still has Stop.

## 0.4.0 — 16 November 2026

Low-delay screen sharing on top of 0.2.5. Both computers must run 0.4.0.

There is no released 0.3.0: that number was a test build of the screen-quality work
(its changes came out in 0.2.2). 0.4.0 replaces it; install 0.4.0 over it.

- **Screen sharing with a low delay**, for a game picture between two paired computers
  on the same network (Evani.Live's Evani.Link source):
  - **The picture stays on the graphics card** from capture to video on an NVIDIA card:
    capture, shrinking, colour conversion and H.264 all happen there, with the driver's
    own encoder called directly and set for low delay (constant bitrate with room for
    one picture, no picture waits for a later one, a key picture only when a viewer
    asks). About 2 ms a picture at 1920 × 1080 on an RTX 4060 Ti. Other cards keep the
    Windows encoder from 0.2.2; with no hardware encoder the software one is used.
  - **Pictures travel on a connection of their own** between the two computers: same
    pairing, same pinned keys, encrypted, only on the same network and never through
    a relay. A late picture is given up instead of holding the rest back, and the
    viewer gets a fresh key picture. When the network struggles the picture goes soft
    for a moment instead of late.
  - **After a network drop the picture comes back by itself**, on a fresh key picture
    and never an old backlog. Tested with a 5 s drop: noticed after 1.2 s, pictures
    back 1.6 s after the network returned.
  - A steady rhythm even when the screen stands still, and the card's work for the
    shared screen goes ahead of a game's while a real screen is shared.
- **A summary once a second for viewers** (local API): the delay from the screen to
  the viewer with each stage on the way, pictures a second, dropped pictures, and
  `stalled` and `resumed` records. A viewer can ask for a key picture
  (`POST /v1/screen/sources/{id}/key`). See `docs/API.md` section 6.
- **Wi-Fi**: while the real screen is watched, Evani.Link asks Windows to stop the
  Wi-Fi adapter looking for other networks (its media streaming mode), and Windows
  takes that back when the watching stops. `EVANI_LINK_NO_WIFI_STREAMING_MODE=1`
  switches it off.
- **Measuring**: `scripts/screen-measure.mjs` (and the double-click file "Measure the
  screen link.cmd" next to the installer) measures the delay stage by stage, pictures
  a second and dropped pictures, on one PC with a test picture or between two PCs with
  the real screen, and ends on a result page with pass or fail. What was measured so
  far, and the cause of the lag it replaces, is in `docs/screen-latency.md`.

## 0.2.5 — 16 November 2026

Transfer robustness on top of 0.2.4. Both computers must run 0.2.5.

- **Every failed transfer says why in plain words**, one sentence per reason: not enough
  room, a file changed while it was sent, a file couldn't be read or saved, nothing
  arrived for too long, the other computer is already taking the most transfers it
  takes at once, too many files, a name or path too long, a name the other computer
  can't hold, the link dropped, cancelled, a file failed its checks. Jobs show the
  sentence.
- **Spare room is kept while receiving, not only at the start**: if the disk fills up
  during a transfer (another program writing, say), Evani.Link stops before it would eat
  into the 1 GB it keeps free, says how much room is needed, and carries on from where
  it stopped once room is freed.
- **At most 100,000 files in one transfer**, checked before anything is sent, with a
  plain message; paths over 1,024 bytes or names over 255 get a plain message too.
- **A stalled transfer gives up** after about four minutes with nothing arriving (it
  asks again three times first) and keeps what arrived; sending again carries on.
- **A file that grows after it was read** (but before the transfer ends) is caught too.
- Tested: a receiver killed 100 times in the middle of a 1 GB transfer lost nothing it
  had confirmed and finished byte-identical; switching on detailed logging during a
  transfer leaves the link and the transfer untouched.

## 0.2.4 — 16 November 2026

Robustness on top of 0.2.3. Both computers must run 0.2.4.

- **"Trying again in 12 s"**: when a computer isn't linked, the window, the tray menu
  and `evani-link status` say when Evani.Link tries again, counting down. A computer
  that said it was going to sleep shows **Asleep or off**.
- **Copy diagnostics** (About): one click puts a short report on the clipboard for
  support: version and build, system, firewall, how each computer is connected and the
  last connection attempts. Keys, codes, tokens, tickets and addresses are left out.
  **Detailed log for 1 hour** writes more detail and switches back by itself; the top
  bar and the tray say while it is on.
- **Use only this network adapter** (Settings): pick one adapter (Wi-Fi, Ethernet...)
  for Evani.Link, or leave it on Any.
- **A computer that isn't paired** and tries to connect shows one card with its
  fingerprint (never more than one per 10 minutes); it can't pair from there. When a
  link is refused (Premium needed, versions differ, the same identity twice...), a card
  says why in plain words.
- **Steadier links**: any data received keeps a link alive (a long transfer is never
  mistaken for a dead link); a stuck handshake gives up after 30 s; every attempt looks
  up the other computer's addresses afresh and drops addresses that stopped working; at
  most four attempts run at once; a computer that is off costs under 1 % of a core.
- **Sleep and wake**: every sign of a wake (either wake notice, a network change, the
  clock jumping, a timer running very late) leads to one fresh check of the links, never
  a burst. Starting before the network is up no longer fails: Evani.Link waits for it.
- **A job resumed after a restart no longer stays at "running"**: a computer that
  restarted could link before it was ready for jobs and miss the other computer's
  job list.
- **A file changed while it is sent** (made longer or shorter) stops the transfer with
  a plain message; send it again to send the new version.
- **Release builds carry no unused server names** (Iroh's default relay names are left
  out; the test kit still uses n0's public servers for introductions).
- The tray app restarts a crashing Evani.Link at once, then after 1 s, then stops and
  says "stopped itself"; Restart starts it again.

## 0.2.3 — 16 November 2026

Reliability fixes on top of 0.2.2. Both computers must run 0.2.3.

- **A finished job's result is no longer left waiting**: if the link was replaced while
  the result was on its way back, the worker now sends it again by itself instead of
  waiting at "returning" for a reconnect that never came.
- **A busy computer keeps its links**: reading free resources (disk, graphics card) no
  longer holds up the link, so a busy computer is not dropped as "silent" and
  reconnects promptly after a restart.
- **"Asleep" shows reliably**: a computer going to sleep no longer reconnects in the
  moment before it sleeps, and its "going to sleep" goodbye is not lost on a busy link,
  so the other computer shows it asleep, not reconnecting.
- **No stray job programs**: if Evani.Link was stopped abruptly just as a job
  started, the job's program could be left behind, frozen, keeping the job helper
  file in use; it now starts inside its sandbox, so it always ends with Evani.Link.
- **Premium ending**: a queued job cancelled because Premium ended says so on both
  computers (before, the one that heard it from the other just said "cancelled").

## 0.2.2 — 16 November 2026

- **Share keyboard and mouse** (Evani Premium, off until you turn it on, on each PC): one
  mouse and keyboard for your paired PCs. Push the pointer off the edge of the screen
  towards the other PC and it carries on there; push it back to return. Arrange where
  each PC sits (left, right, above, below) in the new **Keyboard & mouse** tab, and tick
  which PCs may use this one. Press **Ctrl+Alt+Esc** on either PC (you can change it) to
  bring the mouse and keyboard back at once. While another PC uses this one, a banner
  says so at the top of the screen, with **Stop**. Nothing is typed into a locked
  screen, Ctrl+Alt+Delete always stays on the PC you're at, and keys are let go if the
  link drops. Windows running as administrator and the lock screen can't be controlled
  yet; on a Mac it hasn't been tried yet.
- **Share what I copy** and **Paste from**: text and pictures you copy reach the other
  PC when the pointer moves there; copied files come over when you paste them there.
  Or choose **Paste from <PC>** in the window, in the tray menu (**Paste from…**), or by
  right-clicking a folder or the Desktop (**Paste from another PC**). The right-click
  entry stays hidden until the feature is on, and is removed when you uninstall.
- **Screen sharing, faster** (from the screen-quality work): the graphics card's own
  H.264 encoder at up to 60 pictures a second and full screen, a **Picture quality**
  choice on the sharing PC (Best quality, Balanced, Low delay), and a speed-up at
  2560 × 1600 (about 22–26 pictures a second instead of 15 on a busy PC).
- `evani-link paste-from <PC> [--into <folder>]` and `--newest` on the command line.
- Both computers must run the same version: a 0.2.1 computer and a 0.2.2 computer say
  "runs a different version", and jobs wait until both are updated.

## 0.2.1 — 16 November 2026

- **Pairing code box** works: it takes typing and pasting again.
- **Single window**: Evani.Link opens one window, not several.
- **Folder jobs with many files**: sending a folder with tens of thousands of files no
  longer stops at "the job's argument list is too long" (the file list travels in a
  manifest, not on the command line).
- **Disk headroom**: Evani.Link checks there is room on the disk before a transfer and
  stops with a clearer message saying which computer is short of space and by how much.
- **Screen sharing**: share this computer's screen to a paired computer, and watch a
  paired computer's screen, over the same link (nothing goes through a third party).
- **Build identity**: About and `evani-link status` show the version, the short git
  commit and the build date; `evani-link --version` shows them too.
- Both computers must run the same version: a 0.2.0 computer and a 0.2.1 computer say
  "runs a different version", and jobs wait until both are updated.

## 0.2.0 — 15 November 2026

- First kit: pair two computers, link them directly, run jobs for each other, the tray
  app, the background agent, the connection record and the installer for the first
  two-computer test (`link/dist/morning-test`).
