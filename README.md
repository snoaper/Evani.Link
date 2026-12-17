# Evani Link for Codex

[Download the latest release](https://github.com/snoaper/Evani.Link/releases/latest) · [Build from source](BUILD.md) · [API](link/docs/API.md)

Build **0.7.5 on Mac** and **0.7.4 on Windows** put the two computers and four sharing controls on Home. Pair a Windows PC with another Windows PC, two Macs, or a Mac and a PC. Either computer can send and receive. The agent and Codex plugin keep protocol version 0.7.0. Use build 0.7.4 or newer on **both** computers for the new controls. Published releases may lag this source branch.

## Set up the computers

1. Quit the old tray or menu bar app before updating. Keep your pairings and preferences. On Windows x64, extract the whole ZIP and run **Launch Evani Link.cmd**. On an Apple silicon Mac with macOS 14 or later, move the app to Applications and open that copy. See [Mac setup](link/installer/macos/Start%20here.txt) for updates and permissions.
2. On the same local network, choose **Add computer** on each. Start on one side and join on the other. Compare the fingerprints on both computers before confirming. Already paired computers reconnect automatically.
3. On Home, pick the other computer by name. Matching names have a short ID. Choose **Share from** to send devices from here, or **Use from** to receive them here. Choosing a computer or direction gives no permissions.
4. Use **More** for screens, Codex, jobs and settings. Click the Evani.Link name to return Home.

This preview uses the existing preview entitlements. Windows builds are unsigned and use WebView2. The optional installer offers startup and firewall integration. Portable and installed copies share settings. A local Mac build normally has an ad hoc signature and lacks notarization. Verify your source and archive before installing.

## Use one keyboard and mouse

On the computer with the physical keyboard, enable **Keyboard & mouse** under **Share from**. On the other computer, choose **Use from** that computer and enable **Keyboard & mouse** to let it control this one. For bidirectional control repeat with the roles reversed.

Choose **Arrange displays** and put the screens where they sit on your desk. Push the pointer through the facing edge. The default shortcut to return is Ctrl+Alt+Esc (Control+Option+Esc on a Mac). Allow up to 15 seconds for the other computer to retry. Clipboard sharing has its own switch. Use **Copy here** on the receiver, then paste.

On Mac, Home stays available if keyboard access is missing. If the switch already looks on after an update, choose **Replace old approval… → Reset Evani.Link and open Settings**. This clears only Evani.Link’s old Accessibility entry. Enable Evani.Link again in macOS. If missing, choose **+** and add it from Applications. Link checks the listener automatically. Approve access in macOS. A Windows firewall warning describes new inbound connections. **More → Computers** shows connection details. Keep untrusted networks public.

## Share a camera or microphone

Both devices require a paired computer on a direct local network. Grant just the needed device under **Share from**. On a Mac the first grant may request camera or microphone access. A grant is saved for that computer. Capture starts on demand. A visible notice identifies the user of each active device. **Stop sharing** revokes that device for that computer.

On the other computer choose **Use from**, then **Open camera** for live video or **Choose output** and **Start** to listen. Use headphones to prevent feedback. Closing the preview stops video. Closing Home stops both local receivers. A camera open separately in a call app must be closed there. No screen share, Codex grant or plugin is needed for physical sharing.

### Use in a call

Open **Use in Zoom, Discord or other apps** on the receiving computer. When Link detects one matching virtual cable it offers **Send to** that named output. Otherwise use the output picker. Setup links open the providers’ websites only when clicked.

| Receiver | Camera in the call app | Microphone in the call app |
| --- | --- | --- |
| Windows 11 | Choose **Set up camera** once and approve the Windows administrator request. Close the preview. If several cameras are available, choose **Use for calls** for the intended computer. Select its named camera in your call app. | With [VB-CABLE](https://vb-audio.com/Cable/) installed, choose **CABLE Input** in Link and **CABLE Output** as the microphone. |
| Mac | In [OBS](https://obsproject.com/kb/virtual-camera-guide) capture only the **Evani.Link Camera** window, start Virtual Camera and choose **OBS Virtual Camera** in the call app. | With [BlackHole 2ch](https://existential.audio/blackhole/) installed, choose **BlackHole 2ch** in Link and as the microphone in the call app. |

The OBS option also works as an alternative on Windows. The direct Windows camera component requires Windows 11. OBS and virtual audio cables are separate installations. macOS may require approval for [OBS Virtual Camera](https://obsproject.com/kb/virtual-camera-troubleshooting). Keep a physical mic selected as your system input and headphones as your call output. Link uses the default physical microphone and a physical camera. It does not record media.

## Optional Codex control

Only the computer running Codex needs a plugin. On Windows, open PowerShell in the extracted ZIP folder and keep the folder for updates. On Mac follow the instructions in **Start here.txt** next to the app.

~~~powershell
codex plugin marketplace add .
codex plugin add evani-link@evani-link-local
~~~

Open a new Codex chat and ask “Open Evani Link and list my computers.” On an attended worker choose **More → Screens** to allow viewing. For control, allow the controller under **Use from → Keyboard & mouse**. Then choose **More → Codex**, select the controller and click **Allow for 15 minutes**. Stop with the release hotkey or yellow banner. To end viewing, turn off sharing in Screens. Turn on **Open to jobs** separately for background work.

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

## Project governance

[Chris Pearson (@snoaper)](https://github.com/snoaper) is the sole maintainer of this official repository. He sets the project's direction, decides which contributions to merge, appoints maintainers and publishes official releases.

Community contributions are welcome. You can fork this project, maintain your own version and share it under the [MIT License](LICENSE). Independent forks are unofficial unless Chris explicitly endorses them.
