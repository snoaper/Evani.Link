# Apple silicon preview

For version 0.7.0, use [Start here](Start%20here.txt). The portable app launches the agent while open, with no login item installation. It contains the Codex marketplace and five arm64 programs. Build with `bash link/installer/macos/build.sh`. The current preview uses macOS 14 or later for ScreenCaptureKit and requires a physical Mac test.

## Earlier installer design

The older installer notes below describe planned optional integration. LaunchAgent registration, Quick Actions and automatic updates are outside the portable build.

| File | What it is |
|---|---|
| `bundle-id.txt` | The bundle identifier, frozen (robustness 10): macOS ties the Local Network and Login Items permissions to it. `app.evani.link` is a placeholder until the owner's D2 answer (publisher and domain); write that answer here when it changes. `link-tray/tests/no_core.rs` fails if `tauri.conf.json` or `Info.plist.part` differ from it. |
| `Info.plist.part` | Keys merged into `Evani.Link.app/Contents/Info.plist`: menu-bar only (`LSUIElement`), the Local Network explanation and the Bonjour service types local discovery uses (`_evanilink._udp`, `_evanipair._udp`, from `link-core/src/discovery.rs`). |
| `app.evani.link.agent.plist` | The LaunchAgent, placed in `Contents/Library/LaunchAgents/` and registered with `SMAppService` on first launch; `RunAtLoad` and `KeepAlive`. Its label is `link-agent`'s `MAC_LAUNCH_AGENT_LABEL`. |
| `entitlements.plist` | Hardened runtime with the minimum: network client and server. |
| `verify-install.sh` | What `verify-install.ps1` checks on Windows, for a Mac. |

Nothing here has run on a Mac yet (no Mac available, D4). The Rust code for macOS
is type-checked on Windows by `link/scripts/mac-typecheck.ps1`.

## Shared keyboard and mouse (Premium), not tried on a Mac yet

- **Accessibility permission.** Capturing and moving the pointer and keys uses a Quartz event tap and posted events. macOS asks for *Privacy & Security > Accessibility* the first time "Share keyboard and mouse" is turned on; the agent tears the tap down at once if the permission is taken away, and the window says so.
- **Paste from another PC.** `paste-from-quick-action.sh` (copy it into `Evani.Link.app/Contents/MacOS/`, executable) is the body of a Finder Quick Action: in Automator make a Quick Action that receives "files or folders" in Finder, add one "Run Shell Script" step (`/bin/sh`, input "as arguments") that runs the script with `"$@"`, and save it as "Paste from another PC". It calls `evani-link paste-from --newest --into <folder>` and shows the result as a notification. The Windows installer adds the matching right-click entry by itself; on the Mac this step is still manual.
