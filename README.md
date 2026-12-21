# Evani Link for Codex

[Download the latest release](https://github.com/snoaper/Evani.Link/releases/latest) · [Build from source](BUILD.md) · [API](link/docs/API.md)

Build **0.7.19** adds independent sound and microphone choices on Home, fixes Mac mouse clicks on Windows and keeps one Mac rollback ZIP. The pairing protocol and Codex plugin version remain 0.7.0. Check the app build in **More → About**.

Choose **Connect to Mac** or **Connect to PC** on Home. Link remembers your Advanced choices for that pairing and reconnects automatically, including computer sound. Two Windows PCs, two Macs or a Mac and a PC can send and receive.

For a home network, check **More → Settings → Connections** on both computers. **Same network only** keeps internet linking off. A direct connection can still cross the internet if you enable internet linking. Enable **Ask me before each job** if you accept jobs and leave unused sharing switches off. Upgrading keeps existing settings and pairings.

## Set up the computers

On Mac, signed updates replace **Applications → Evani.Link**. After a successful start, Link keeps one verified rollback ZIP in its own update cache. It retires old app bundles created under its hidden backup names. Manually named copies and downloaded installers stay where you put them.

1. Quit the old tray or menu bar app before updating. Keep your pairings and preferences. On Windows x64, extract the whole ZIP and run **Launch Evani Link.cmd**. On an Apple silicon Mac with macOS 14 or later, move the app to Applications and open that copy. See [Mac setup](link/installer/macos/Start%20here.txt) for updates and permissions.
2. On the same local network, choose **Add computer** on each. Start on one side and join on the other. Compare the fingerprints on both computers before confirming. Already paired computers reconnect automatically.
3. On Home, pick the other computer by name. Matching names have a short ID. Choose **Connect** for the selected computer. For individual devices, open **Advanced** and choose **Share from** or **Use from**. Choosing a computer or direction alone gives no permissions.
4. Use the cog beside a switch to change its settings. Use **More** for additional screen, Codex, job and connection controls. Click the Evani.Link name to return Home.

This preview uses the existing preview entitlements. Windows builds are unsigned and use WebView2. The optional installer offers startup and firewall integration. Portable and installed copies share settings. A local Mac build normally has an ad hoc signature and lacks notarization. Verify your source and archive before installing.

## Watch a screen or use the other computer as a speaker

- **Picture and sound.** On the sending computer, choose the receiver on Home and turn on **Share from → Screen**. The screen cog lets you choose picture quality and whether to include computer sound. On the receiver, turn on **Use from → Screen**. Link and Evani Live can share the same feed. Mute Link to silence local playback. Use the desktop audio control in Live to mute the stream independently.
- **Sound alone.** With Screen off, turn on **Share from → Computer sound** on the sender and **Use from → Computer sound** on the receiver. To continue after closing a picture, use the sound cog on each end to send and play without a picture. Turn off Computer sound when finished. The speaker feed carries apps, games and alerts from the sending computer’s output. It does not include the separate microphone feed or sound made by the TV itself.
- **Test Windows sound.** Play an app through the default Windows output. Keep that device selected. Link reads its playback mix and does not add a Windows speaker. On the Windows sender, **Ready for** means the other computer can connect. **Connected · Waiting for sound** means the receiver is listening but Link has no audible samples yet. **Sending audio** appears after Link sends samples with a signal. Link retries automatically while playback is selected. **Retry sound** also requests an immediate attempt. Check the Windows app’s output assignment in Volume mixer if the link is quiet.
- On a Mac, allow system audio capture in macOS when asked. On the receiver, use the **Computer sound** cog to choose **Play through**. Pick built-in speakers or headphones just for Link, or keep the system default. Link remembers this choice for each computer. On Windows, keep a working playback device selected even if the display has no speakers. If Link pauses a return feed to prevent echo, use one direction at a time.
- Home remembers your preferences. Temporary screen and speaker grants end when the sending agent quits. A saved Home connection resumes its selected devices. Existing combined **Allow peripherals** grants stay separate. Check **Screens** for current watchers. Under **Share from**, **Share resources** lets paired computers run approved jobs here. Its cog opens Settings. Switching jobs off and on keeps your approval rules and limits.

## Connect once and keep your choices

On Home, pick a paired computer and choose **Connect**. The first connection offers keyboard and mouse, file and website drags, clipboard, screen, sound, camera and microphone. To choose only some of these, open **Advanced** first. A computer can offer only its own devices. The first time you share in the other direction, make that choice on the other computer too. Operating system permissions remain local.

**Advanced** saves each switch as you change it. **Disconnect** stops the connection and keeps your selection for the next **Connect**. **Enable all** explicitly replaces a custom selection. Pairing, selecting a computer, opening settings or losing the link cannot turn on a device you switched off. Job approvals, the independent resource switch and temporary Codex control stay separate.

Link restores a remembered screen and sound connection only to the same trusted pairing on your home network. Pause suspends it. Unpairing removes the connection. For a separate speaker, enable **Computer sound** in the appropriate direction. Link waits for the selected output and retries after a dropout, even if it takes more than 30 seconds. Stopping or muting the player takes priority.

On Home, pick **Play sound on** and **Use microphone from**. Either computer can supply either device. Make a choice on one computer and the linked Home screen reflects it. For example, choose **Mac** for a monitor connected to the Mac and **This PC** for a USB microphone on Windows. The system plays the received sound alongside the selected computer’s own apps. Moving the pointer never changes either choice.

Link uses the selected computer’s default output. In macOS choose **System Settings → Sound → Output**. In Windows choose **Settings → System → Sound → Output**. Switching the default to a monitor, headphones or speakers redirects Link playback automatically. To reserve a particular device for Link, use **Advanced → Computer sound → Play through**. Explicit stops and mutes take priority.

These choices require a saved Home connection on both computers and the relevant sharing permissions. Call apps on the borrowing computer need the Evani.Link Microphone input described below. An app using its own physical microphone bypasses this setting. Both systems retain control of their own hardware permissions and volume.

## Use one keyboard and mouse

On Home, **Advanced → Keyboard & mouse** is one switch for both directions with the selected computer. It is the same switch under either tab. The detailed controls for one-way setups remain available in **More → Keyboard & mouse**. Each owner controls their own permissions.

On two computers running 0.7.18 or later with a saved Home connection and two-way access, either keyboard can type on the desktop with the pointer after a handoff. If you change your mouse’s hardware selector, move it on the new computer to take control. The previous pointer stays hidden. Link does not need to know your channel numbers. The shared keyboard returns locally on release, disconnect, lock or loss of permission.

### Locked computers

Link runs in the signed-in desktop session. On an unlocked Mac, a password field in a regular application can keep ordinary pointing while Link pauses typing, clipboard handoff and drops. Keyboard sharing resumes after the app leaves Secure Keyboard Entry. A system lock, sign-in screen or administrator prompt still requires local input. Use the hardware channel for that computer to sign in. The pairing remains available after unlock.

Choose **Arrange displays** and put the screens where they sit on your desk. Push the pointer through the facing edge. The default shortcut to return is Ctrl+Alt+Esc (Control+Option+Esc on a Mac). Allow up to 15 seconds for the other computer to retry. Clipboard sharing has its own switch. Use **Copy here** on the receiver, then paste.

### Cross the edge

When your mouse is connected to the Mac, Link temporarily takes focus on the Mac while you control the other computer. This lets macOS hide and detach its cursor. Link returns focus to your previous app unless you switched apps yourself. A background guard corrects drift until the other desktop hands the mouse back. The normal release shortcut also stops the guard.

Hitting the wall stops the pointer. Continue pushing outward for approximately 38 logical pixels after contact, about 1 cm at 96 dpi. Mouse speed affects the physical distance. Link keeps the height of the first contact through small sideways movements. Sliding along the edge selects another height. Screens with different resolutions use the same proportion along the edge. Touching a corner or moving a window does not switch computers. The old cursor hides and the new one appears 16 logical pixels inside the other display. Local physical input wakes an idle cursor. A dropped connection or the release shortcut ends control.

### Drag files and websites

- **From Windows to Mac.** Hold the left mouse button on a file or folder in Explorer or on the Windows desktop. Push through the shared edge and release on the Mac desktop. A drop in a recognised Finder folder goes there. Other on-screen releases, including over apps, copy to Desktop. The **Copy to Desktop** target at the top always chooses Desktop. Press Esc to cancel. If macOS asks, allow Evani Link to save files to Desktop. Check **Privacy & Security → Files and Folders** if you previously denied it.
- **From Mac to Windows.** Drag from Finder to the Windows desktop or an Explorer folder. A thumbnail or file icon follows the pointer without covering the drop point. A Windows drop on a surface that accepts nothing can go to Downloads.
- **Either mouse position.** You can pick up files on the far computer and return with the same mouse. Link copies the files and leaves the originals in place. A Mac adds a number if a destination name is taken. Press Esc or push back through the edge before releasing to cancel.
- **Browser tabs.** Hold a tab in Edge or another supported browser and push the pointer through the shared edge. When the site name appears beside the pointer, release anywhere on the other screen. The computer uses its own default browser, such as Safari on a Mac or Firefox on another PC. Press Esc or return across the edge while holding the button to cancel. Either computer can own the mouse.
- **What transfers.** Link opens the HTTP or HTTPS address, including the query and page section. The original tab stays open. Sign-ins, page history, scroll position and unsaved forms stay with it. Links can contain private information. Check which computer you are sharing with.
- **Browser support.** Link accepts native web link drags. It also recognises detached tabs in Safari, Edge, Chrome, Firefox and other supported browsers when the operating system exposes a browser tab and a complete address. If a browser only exposes a moving window, drag the page link from the address bar instead. Internal browser pages and URLs containing a username or password are excluded.
- **Saved logins.** For Safari and Edge, use [Apple’s iCloud Passwords setup for Windows](https://support.apple.com/guide/icloud-windows/icw2babf5e03/icloud). For Edge on both computers, use [Microsoft’s profile sync settings](https://support.microsoft.com/en-us/edge/change-and-customize-sync-settings-in-microsoft-edge). Link does not copy password databases, cookies or browser profiles. Clipboard sharing can still carry sensitive text you copy yourself. Turn it off before copying secrets.
- **Availability.** File and website drags require a local connection with keyboard and mouse access for the selected pair. No drive is mounted. Some application-specific drag formats and protected windows cannot be transferred.

**Take a screenshot on the Mac.** With the Windows keyboard controlling the Mac, press **Print Screen** or **Win+Shift+S** and drag over the area. Press Esc to cancel. The selection goes to the Mac clipboard. Press Ctrl+V to paste on the Mac with the default Ctrl and Command swap. Clipboard sharing and screen sharing can stay off.

A dedicated keyboard or mouse button works if it sends one of those shortcuts. If a button opens a Windows tool directly, assign it to **Win+Shift+S** in your device software. Windows build 0.7.9 handles that shortcut and virtual keys without scan codes. The Mac also accepts ordinary Print Screen from older Windows builds.

On Mac, Home stays available if keyboard access is missing. If the switch already looks on after an update, choose **Replace old approval… → Reset Evani.Link and open Settings**. This clears only Evani.Link’s old Accessibility entry. Enable Evani.Link again in macOS. If missing, choose **+** and add it from Applications. Link checks the listener automatically. Approve access in macOS. A Windows firewall warning describes new inbound connections. **More → Computers** shows connection details. Keep untrusted networks public.

## One microphone for two computers

Use a paired computer on the same local network. No Codex or screen sharing permission is needed.

1. On the computer with the mic, open **Share from**, turn on **Microphone**, choose the physical input and press **Share microphone**. **Both computers** is the default. Use that mic in your apps here as usual.
2. On the other computer, open **Use from**, select the source computer and turn on **Microphone**. If prompted, use **Set up microphone** inside Link, finish the system approval and choose **Check again**. On a Mac, finish any calls first because setup reloads audio.
3. Choose **Evani.Link Microphone** in the receiving call app. The choice stays on across calls and Link restarts. The hardware closes when the last listener leaves. **Listen** is a separate temporary preview through an output you pick.

For **Codex dictation** and other apps that use the Mac default, open **Use from → Microphone → Mac input** and choose **Use Evani.Link as Mac default input**. On Mac build 0.7.6, use **System Settings → Sound → Input → Evani.Link Microphone**. Apps using the shared default hear silence while the PC is offline. The speaker output stays unchanged. **Switch back** restores the previous input during the same Link session if it is still connected. You can always choose another input in System Settings.

**Both computers** is the default for the shared microphone. For a PC microphone and Mac speakers, keep the selected physical microphone in Windows and use **Evani.Link Microphone** on the Mac. The optional **Follow mouse** control in the microphone settings gates only the shared microphone input. It never switches speakers. Apps that open the physical microphone directly can still hear it.

**Stop sharing** revokes the named computer’s permission. The receiver’s switch stops using that mic in local apps. If you unplug a selected mic or disconnect the selected computer, Link waits for it. It never substitutes another input or plays the call on speakers.

### Availability in this preview

| Feature | Mac | Windows |
| --- | --- | --- |
| Share a physical mic or camera, listen and preview | Yes | Yes |
| Evani.Link Microphone for call apps | Included for Apple silicon | Requires a Microsoft-signed Evani.Link driver. Source builds without the signed package show this limit in Home. |
| Evani.Link camera for call apps | Preview in Link | Windows 11 includes **Set up camera**. Choose **Use for calls** and select the named camera in your app. |

The computer with the mic can use its own hardware directly with **Both computers**. For example, a Windows mic can supply Windows apps and a Mac with Evani.Link Microphone installed, even when the Windows build lacks a virtual mic. **Follow mouse** requires the call input on both computers.

## Share a camera

Choose the paired computer under **Share from** and turn on **Camera**. On the receiver, choose **Use from → Open camera**. For call apps, open **Use in Zoom, Discord or other apps**. Closing Home stops previews. A call app using the camera separately must close it there. Link saves no media.

## Optional Codex control

Only the computer running Codex needs a plugin. On Windows, open PowerShell in the extracted ZIP folder and keep the folder for updates. On Mac follow the instructions in **Start here.txt** next to the app.

~~~powershell
codex plugin marketplace add .
codex plugin add evani-link@evani-link-local
~~~

Open a new Codex chat and ask “Open Evani Link and list my computers.” On an attended worker choose **More → Screens** to allow viewing. For control, allow the controller under **Use from → Keyboard & mouse**. Then choose **More → Codex**, select the controller and click **Allow for 15 minutes**. Stop with the release hotkey or yellow banner. To end viewing, turn off sharing in Screens. Turn on **Open to jobs** separately for background work.

## Check both displays from one Codex session

With both apps and the local plugin updated, ask Codex to check a handoff while you move the physical mouse. The paired computer must share its screen and allow keyboard and mouse for this computer. For example, ask “Watch the Mac handoff for 20 seconds while I cross and return.” Codex can call `link_computers` with `computer` and `watch_seconds` (1 to 30) to compare the two agents. The screen tool reports local and remote pointer position, whether Link requested hiding, OS visibility where available, and counts of crossings, file previews, completed copies and website opens. A missing report means unavailable. The image may omit a hardware cursor. These observations grant no input access and contain no file names, URLs or keystrokes.

## Install later updates

In **More → Settings → Updates, results and space**, turn on **Automatically download signed GitHub updates**. Link checks at startup and every six hours. **Install and reopen Link automatically when idle** also applies the update. Otherwise downloads wait for Quit or a separate update request. **Update and reopen** handles a single update locally. Link waits for control, active transfers, jobs and media sessions to finish. A restart ends temporary grants. Saved Home connections return when their paired computer is available.

**Check paired computers** shows the app build running at the other end. **Update** asks that computer to obtain its own latest signed release and restart Link. Codex can do the same with `link_update` and check the new build after reconnection. Screen capture and the temporary Codex control grant are independent. This works over a direct home connection when the receiver allows that computer to use its keyboard and mouse, has enabled signed downloads and has **Ask me before my other computer updates this one** off. If local approval is required, the owner can use **Update and reopen** on that computer.

The receiver first ships in 0.7.15. Older apps can download this build with their existing updater and install on Quit. They cannot accept a paired update request. Use the complete portable Windows folder or the Mac bundle in Applications and keep the folder writable. The updater verifies the release signature, version, platform, size and digest and saves the previous copy. macOS can request renewed Accessibility, Screen Recording or Keychain approval. Restart Codex after a plugin update.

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
