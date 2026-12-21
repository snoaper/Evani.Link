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

## Files and signing

- `bundle-id.txt` fixes the application identifier at `app.evani.link`. Keep it consistent with the tray and `Info.plist.part`. Changing it would give the app a different identity.
- `Info.plist.part` supplies the menu bar and privacy settings and the Bonjour service types for local discovery.
- `agent.entitlements` lets the agent request microphone and camera access under the hardened runtime. macOS still checks the owner's permission.
- `developer-team.txt` identifies the team that signs the official app, helpers and microphone components. The app and its agent have distinct, stable code signing identifiers.
- `app.evani.link.agent.plist`, `entitlements.plist` and `verify-install.sh` describe the earlier LaunchAgent design. The current portable app starts the agent itself. Use the [release checks](../../../BUILD.md) to verify a distribution.

## Optional Finder Quick Action

Keep custom scripts outside the app. Modifying the installed bundle can invalidate its signature. To use `paste-from-quick-action.sh`, save the executable script in `~/Library/Scripts`. Create a Finder Quick Action in Automator that receives files or folders and runs a shell script with input passed as arguments. Run `"$HOME/Library/Scripts/paste-from-quick-action.sh" "$@"` with `/bin/sh`. The script calls the installed Link command to save the newest available copy into the selected folder.
