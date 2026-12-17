# Building the Apple silicon preview

On macOS 14 or newer with Xcode command line tools, Rust via rustup and Python 3.10 or newer, run `bash link/installer/macos/build.sh` from the source root. This builds for arm64, checks the bridge and paired agents, signs the bundle locally, runs Apple's signature checks and creates a ZIP plus checksum in `dist/macos`. Use a fresh output directory for each build. The optional manual workflow in `codemagic.yaml` runs the same script. It has no publication or automatic triggers. For local builds without a certificate the script signs ad hoc. macOS ties that identity to the exact code, so a rebuild may require fresh Accessibility and Keychain approval.

For signed upgrades, set `EVANI_MAC_SIGN_IDENTITY` to an installed Apple signing identity before running the build. Use the same team and identifiers across releases. Native signing signs the helpers before the bundle and fails if the requested identity cannot sign. Notarization is separate.

The Mac packager compares the new app and agent against the installed copy’s designated signing requirements and warns about changes. To enforce continuity on a release build, set `EVANI_MAC_PREVIOUS_APP` to the verified previous production `Evani.Link.app`. The native build stops before creating a ZIP if either old requirement fails, if the baseline is invalid or if the comparison cannot run. A changed ad hoc binary normally fails this strict check. Never weaken a requirement to pass it. A match cannot guarantee that macOS will retain a user’s privacy decision.

The Mac desktop integration test runs isolated loopback agents with synthetic input and in-memory keys. The build restores the normal agent before packaging. Run `node --test link/scripts/home.test.mjs link/scripts/mac-setup.test.mjs` for offline UI checks. Set `EVANI_LINK_LONG_MEDIA_TEST=1` for a sustained synthetic audio session in the desktop suite.

The Windows and Mac editions share a wire protocol and use version 0.7.0. The optional Mac plugin lives inside the app at `Contents/Resources/Codex`. See [Setup](link/installer/macos/Start%20here.txt) for installation.

# Building the Windows preview

Use the Windows x64 MSVC Rust toolchain, Visual Studio C++ build tools with a recent Windows 11 SDK and C++/WinRT headers, and WebView2. Node.js enables the UI tests. From the source root, run the following in PowerShell.

```powershell
./build-windows.ps1 -LongMediaTest
```

The script builds locked dependencies, tests the API, audio, input, virtual camera, tray and bridge, then runs the desktop tests with generated video and a tone. The longer test also checks for continuous playback to a silent output over 30 seconds. It runs a read-only camera setup check, restores shipping features, builds a fresh portable ZIP in `dist`, checks its contents including `.agents` and writes a SHA-256 file. Use `-Destination` with a new folder name to change the output. A custom `CARGO_TARGET_DIR` is supported. Building installs no camera component, driver or firewall rule.

The desktop test runs three isolated agents. Two exchange audio and video in both directions. The third is refused until explicitly allowed. Two identical names exercise virtual camera selection by ID. Hardware, OS consent, the actual Windows component and real call apps still need testing on the target machines.

To package the worker installer with NSIS 3, set NSIS_HOME to its installation folder or use the Tauri NSIS cache. Run `./link/installer/windows/build-installer.ps1 -NoBuild`. For an installed controller use the portable bundle's plugin. All binaries must match the release version.

The source baseline is Evani.Link v0.6.10 (69aa0c4). This preview keeps the upstream preview feature and entitlement behavior. No Evani.App checkout, user settings or signing keys are required.
