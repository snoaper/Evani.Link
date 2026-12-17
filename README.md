# Evani Link for Codex

[Download the latest release](https://github.com/snoaper/Evani.Link/releases/latest) · [Build from source](BUILD.md) · [API](link/docs/API.md)

Use the Windows or Apple silicon archive for installation. The source checkout needs a build before installing its plugin. Windows builds are unsigned. The Mac app has a local ad hoc signature and has not been notarized. This preview uses the existing preview entitlements.

For the Apple silicon edition see [Mac setup](link/installer/macos/Start%20here.txt) in the source or **Start here.txt** next to the Mac app. Windows and Mac use the same 0.7.0 pairing protocol. Only the computer running Codex needs a plugin.

Control your own paired computers from a central Codex terminal. This Windows and Apple silicon preview includes the native tray app, background agent, command-line client, local MCP bridge and a Codex skill. It runs independently of Evani.App.

## Start here

1. Extract the complete Windows ZIP on every computer. On the controller, open a terminal in the folder containing this file. Keep that folder for local plugin updates.
2. Install the plugin on the controller using the two commands below. Open a new Codex chat and ask “Open Evani Link and list my computers.” On each worker double-click **Launch Evani Link.cmd**. The app uses Windows WebView2.
3. In **Add a computer**, start a pairing on one side and join on the other. Compare the device names and fingerprints and confirm on both computers. All machines must run version 0.7.0. Use the same network for the first connection.
4. On each worker choose what you want to share. **Screens** enables viewing. **Keyboard & mouse** enables remote input for the computers you tick. Then choose **Codex**, select the controller and click **Allow for 15 minutes**. You can stop a grant with the release hotkey or the yellow banner. To stop viewing too, turn off sharing in Screens. Turn on **Open to jobs** separately for background work.

```powershell
codex plugin marketplace add .
codex plugin add evani-link@evani-link-local
```

The optional Windows installer is for computers where you prefer an installed tray app. It offers startup and firewall integration. The portable ZIP works without running the installer. Both use the same local Evani.Link settings. Avoid running older agent versions alongside this release.

## Move a physical mouse from Windows to a Mac

Mac bundle build 0.7.1 uses Link version 0.7.0 so an existing Windows 0.7.0
computer can stay paired. To update the Mac, quit Link from the menu bar
before replacing the copy in Applications. See [the Mac update guide](link/installer/macos/Start%20here.txt).

1. In **Keyboard & mouse**, turn on sharing on both computers. On the Windows PC, place the Mac on the left if that is where you want the pointer to cross.
2. On the Mac, allow the Windows computer in **Keyboard & mouse**. In macOS **System Settings > Privacy & Security > Accessibility**, enable the copy of Evani Link installed in Applications. If it is missing, use **+** and choose the app.
3. On the Mac, the listener starts automatically after permission is granted. Check for **Accessibility granted · Listener active**. Allow up to 15 seconds for the other computer to retry. Push the pointer past the outside left edge of the Windows desktop.

If the pointer flashes back immediately, check the Mac's Accessibility setting. This handoff needs no screen sharing or timed Codex control grant. The permission checkbox on Windows controls the reverse direction. Ctrl+Alt+Esc is the default shortcut to take control back.

## Try it in Codex

- “List the paired computers, their operating systems, free memory and GPUs.”
- “Show me the shared screen on Studio. Click the selected application's View menu and verify what opened.”
- “Send this file to Laptop and report its transfer ID and completion.”
- “Calculate hashes for this file on my two open computers and compare their results.”
- “Render the first 10 frames of this trusted Blender file on Studio and keep track of the job.”

The plugin uses the agent's per-user named pipe on Windows or Unix socket on macOS. It opens no web control port. The local Codex client receives JPEG snapshots for reasoning. A screenshot passed to Codex can be processed by the model provider. Use the Link **Screens** tab for continuous video. Every input action requires a fresh image from the same paired computer in the same MCP session. The token expires after 60 seconds. Control is for an attended, unlocked primary display. Keyboard text currently uses US keyboard positions. Local keyboard and monitor permissions still apply.

## Files and jobs

Use **Codex** on the receiver to check transfer IDs and inbox paths. Incoming files are saved under their transfer ID to avoid name collisions. Rename the received copy as needed. A single push uses the active grant and is limited to 512 MiB. For the other direction, copy a file with Link clipboard sharing enabled and ask Codex to receive it into a specific folder. The source machine must allow that computer. No remote file browser is exposed.

The bridge runs registered GPU reports, file hashing and Blender frame-range jobs. Blender must be available on the selected worker. A local file is staged on its own for a job. A folder explicitly selected for hashing includes its contents. Copies under the local Link settings folder's `codex-job-inputs` and `app/evani.codex/out` support transfers and retries. They can be removed after the work and any retries are finished. An accepted file transfer may finish after the control session ends.

## License

Evani Link is available under the [MIT License](LICENSE). Third-party code and bundled libraries retain their own licenses. See [credits](link/CREDITS.md) and [notices](link/THIRD-PARTY-NOTICES.md).
