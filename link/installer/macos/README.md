# Apple silicon preview

For app build 0.7.21 and Link protocol 0.7.0, use [Start here](Start%20here.txt). The portable app launches the agent while open, with no login item installation. It contains the Codex marketplace and six arm64 programs. Build with `bash link/installer/macos/build.sh`. The preview uses macOS 14 or later. See [the build guide](../../../BUILD.md) for signing options.

The official Developer ID release goes through the [distribution checks](../../../BUILD.md) after the preview build. Install the release to keep a consistent app identity. Moving from an older ad hoc copy can trigger a fresh decision in System Settings. Developer ID signing cannot grant or guarantee any privacy permission.

## Verifying setup on a Mac

- Launch the installed copy from Applications. If Keychain access is cancelled, the app should wait for **Try again** and keep the original device and pairing.
- With sharing off, Home leaves every new grant off. With sharing enabled and access missing, Home opens with keyboard and mouse recovery alongside the other controls. **Check again** uses an independent status check without accessing Keychain.
- On a paired Mac, **Use one Keychain item** adds a single protected record for the next launch. Cancelling an access request must never fall back to another prompt.
- Share a microphone or camera only after selecting the other computer. A preview or listener should activate the sharing notice even with Home closed. Stop one device and check the other continues. Verify both Macs in a Mac pair and both roles with a Windows PC.
- With an offered mic selected for calls, check that Mac input shows the current default. Opening Home, cancelling setup and losing a connection leave that default alone. Choose Use Evani.Link as Mac default input and test dictation. Check that Switch back targets the same previous device and becomes unavailable when that device is disconnected.
- To reproduce an ad hoc update, install a different build over a previously approved copy after quitting Link. If macOS still shows the old switch on, **Replace old approval** offers an inline confirmation in Home and Keyboard & mouse. Test Cancel first. Once confirmed it resets just `Accessibility app.evani.link`, requests access for the current bundle and opens the pane. No administrator command or direct database changes are used.
- After approval, verify that the agent reports both `accessibility_trusted` and `capture_ready`. Test both crossing directions with a paired computer allowed on each receiving side.

## Earlier installer design

The older installer notes below describe planned optional integration. LaunchAgent registration, Quick Actions and automatic updates are outside the portable build.

| File | What it is |
|---|---|
| `bundle-id.txt` | The bundle identifier, frozen (robustness 10): macOS ties the Local Network and Login Items permissions to it. `app.evani.link` is a placeholder until the owner's D2 answer (publisher and domain); write that answer here when it changes. `link-tray/tests/no_core.rs` fails if `tauri.conf.json` or `Info.plist.part` differ from it. |
| `Info.plist.part` | Keys merged into `Evani.Link.app/Contents/Info.plist`: menu-bar only (`LSUIElement`), the Local Network explanation and the Bonjour service types local discovery uses (`_evanilink._udp`, `_evanipair._udp`, from `link-core/src/discovery.rs`). |
| `app.evani.link.agent.plist` | The LaunchAgent, placed in `Contents/Library/LaunchAgents/` and registered with `SMAppService` on first launch; `RunAtLoad` and `KeepAlive`. Its label is `link-agent`'s `MAC_LAUNCH_AGENT_LABEL`. |
| `entitlements.plist` | Hardened runtime with the minimum: network client and server. |
| `verify-install.sh` | What `verify-install.ps1` checks on Windows, for a Mac. |

## Shared keyboard and mouse (Premium)

- **Accessibility permission.** Capturing and moving the pointer and keys uses a Quartz event tap and posted events. macOS asks for *Privacy & Security > Accessibility* the first time "Share keyboard and mouse" is turned on; the agent tears the tap down at once if the permission is taken away, and the window says so.
- **Paste from another PC.** `paste-from-quick-action.sh` (copy it into `Evani.Link.app/Contents/MacOS/`, executable) is the body of a Finder Quick Action: in Automator make a Quick Action that receives "files or folders" in Finder, add one "Run Shell Script" step (`/bin/sh`, input "as arguments") that runs the script with `"$@"`, and save it as "Paste from another PC". It calls `evani-link paste-from --newest --into <folder>` and shows the result as a notification. The Windows installer adds the matching right-click entry by itself; on the Mac this step is still manual.
