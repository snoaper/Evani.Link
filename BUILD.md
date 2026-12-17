# Building the Apple silicon preview

On macOS 14 or newer with Xcode command line tools, Rust via rustup and Python 3.10 or newer, run `bash link/installer/macos/build.sh` from the source root. This builds for arm64, checks the bridge and paired agents, signs the bundle locally, runs Apple's signature checks and creates a ZIP plus checksum in `dist/macos`. Use a fresh output directory for each build. The optional manual workflow in `codemagic.yaml` runs the same script. It has no publication or automatic triggers. For local builds without a certificate the script signs ad hoc. macOS ties that identity to the exact code, so a rebuild may require fresh Accessibility and Keychain approval.

For signed upgrades, set `EVANI_MAC_SIGN_IDENTITY` to an installed Apple signing identity before running the build. Use the same team and identifiers across releases. Native signing signs the helpers before the bundle and fails if the requested identity cannot sign. Notarization is separate.

The Mac desktop integration test runs isolated loopback agents with synthetic input and in-memory keys. The build restores the normal agent before packaging. Run `node --test link/scripts/mac-setup.test.mjs` to test the setup screen with simulated states.

The Windows and Mac editions share a wire protocol and use version 0.7.0. The optional Mac plugin lives inside the app at `Contents/Resources/Codex`. See [Setup](link/installer/macos/Start%20here.txt) for installation.

# Building the Windows preview

Use the Windows x64 MSVC Rust toolchain, Visual Studio C++ build tools, Windows SDK and WebView2. In PowerShell from the source root, with Cargo's default target directory, run the following.

```powershell
Push-Location link
cargo build --locked --release -p link-agent -p link-codex -p link-cli -p link-tray -p link-updater -p link-jobs --features link-agent/preview
cargo test --locked --release -p link-agent -p link-codex -p link-cli -p link-tray -p link-updater -p link-jobs -p link-api -p link-input --features link-agent/preview --test m4 --test loopback --bin evani-link-codex
cargo test --locked --release -p link-agent --features link-agent/preview --test product_loopback codex_desktop -- --ignored --nocapture
Pop-Location
./package-windows.ps1 -Destination ./dist/evani-link
```

The desktop integration test starts three isolated agents and uses a generated test picture and a recording input sink. It needs the built bridge alongside the agent. With a custom Cargo target directory set the packaging script's `-Bin` to its release folder. Keep the hidden `.agents` folder when archiving the distribution.

To package the worker installer with NSIS 3, set NSIS_HOME to its installation folder or use the Tauri NSIS cache. Run `./link/installer/windows/build-installer.ps1 -NoBuild`. For an installed controller use the portable bundle's plugin. All binaries must match the release version.

The source baseline is Evani.Link v0.6.10 (69aa0c4). This preview keeps the upstream preview feature and entitlement behavior. No Evani.App checkout, user settings or signing keys are required.
