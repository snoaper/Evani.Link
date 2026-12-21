# Building the Apple silicon preview

On macOS 14 or newer with Xcode command line tools, Rust via rustup and Python 3.10 or newer, run `bash link/installer/macos/build.sh` from the source root. This builds for arm64, checks the bridge and paired agents, signs the bundle locally, runs Apple's signature checks and creates a ZIP plus checksum in `dist/macos`. Use a fresh output directory for each build. The optional manual workflow in `codemagic.yaml` runs the same script. It has no publication or automatic triggers. For local builds without a certificate the script signs ad hoc. macOS ties that identity to the exact code, so a rebuild may require fresh Accessibility and Keychain approval.

For signed upgrades, set `EVANI_MAC_SIGN_IDENTITY` to your Developer ID Application identity and `EVANI_MAC_INSTALLER_IDENTITY` to the corresponding Developer ID Installer identity before running the build. Use the same team and identifiers across releases. Native signing signs the helpers before the bundle and fails if the requested identity cannot sign. Notarization is separate.

The Mac packager compares the new app and agent against the installed copy’s designated signing requirements and warns about changes. To enforce continuity on a release build, set `EVANI_MAC_PREVIOUS_APP` to the verified previous production `Evani.Link.app`. The native build stops before creating a ZIP if either old requirement fails, if the baseline is invalid or if the comparison cannot run. A changed ad hoc binary normally fails this strict check. Never weaken a requirement to pass it. A match cannot guarantee that macOS will retain a user’s privacy decision.

The Mac desktop integration test runs isolated loopback agents with synthetic input and in-memory keys. The build restores the normal agent before packaging. Run `node --test link/scripts/home.test.mjs link/scripts/mac-setup.test.mjs link/scripts/screens.test.mjs` for offline UI checks. Set `EVANI_LINK_LONG_MEDIA_TEST=1` for a sustained synthetic audio session in the desktop suite.

The Windows and Mac editions share a wire protocol and use version 0.7.0. The optional Mac plugin lives inside the app at `Contents/Resources/Codex`. See [Setup](link/installer/macos/Start%20here.txt) for installation.

## Check the dependencies before distributing a build

From `link`, run `cargo audit` with a current RustSec database and review warnings as well as vulnerabilities. Inspect platform-specific dependencies with `cargo tree --locked --target <triple> -e normal -i <crate>`. For updated dependencies, follow [the notices guide](link/docs/NOTICES.md), regenerate notices for both shipping targets and run `node scripts/make-notices.mjs --check --target <triple>` for each one. The targets are `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`.

# Windows system sound check

On Windows, while an app is playing through the default playback device, run the following in `link` to test the actual playback capture before replacing the running application.

```powershell
cargo run --locked --release -p link-audio --example check-speakers -- --levels-only
```

This opt-in check runs for eight seconds. It prints only counts and peak magnitude. It does not open a microphone, keep samples, start a personal agent, modify defaults or send anything over the link. A silent output fails the signal check. The normal build uses generated audio only.

# Building the Windows preview

Use the Windows x64 MSVC Rust toolchain, Visual Studio C++ build tools with a recent Windows 11 SDK and C++/WinRT headers, and WebView2. Node.js enables the UI tests. From the source root, run the following in PowerShell.

```powershell
./build-windows.ps1 -LongMediaTest
```

The script builds locked dependencies, tests the API, audio, input, virtual camera, tray and bridge, then runs the desktop tests with generated video and a tone. The longer test also checks for continuous playback to a silent output over 30 seconds. It runs a read-only camera setup check, restores shipping features, builds a fresh portable ZIP in `dist`, checks its contents including `.agents` and writes a SHA-256 file. Use `-Destination` with a new folder name to change the output. A custom `CARGO_TARGET_DIR` is supported. Building installs no camera component, driver or firewall rule.

The desktop test runs three isolated agents. Two exchange audio and video in both directions. The third is refused until explicitly allowed. Two identical names exercise virtual camera selection by ID. Hardware, OS consent, the actual Windows component and real call apps still need testing on the target machines.

To package the worker installer with NSIS 3, set NSIS_HOME to its installation folder or use the Tauri NSIS cache. Run `./link/installer/windows/build-installer.ps1 -NoBuild`. For an installed controller use the portable bundle's plugin. All binaries must match the release version.

The source baseline is Evani.Link v0.6.10 (69aa0c4). This preview keeps the upstream preview feature and entitlement behavior. No Evani.App checkout, user settings or signing keys are required.

## Building and checking Evani.Link Microphone

The Apple silicon build includes `Evani.Link Microphone.pkg` in `Contents/Resources`. The embedded package installs one input in `/Library/Audio/Plug-Ins/HAL` on the startup disk. Setup warns about a brief audio interruption before approval. It leaves the system audio defaults alone. An existing compatible input needs no reinstall after an app update.

Every build checks the driver with simulated audio. The optional real-device check needs the installed, idle input on a test Mac. It opens only Evani.Link Microphone and sends a 1 kHz tone from an isolated peer. Keep call apps closed. Under `link`, run the following in a fresh shell. The reader counts samples in memory. It never writes a recording.

```sh
native=crates/link-audio/native
export EVANI_LINK_MAC_TEST_READER="$(mktemp -d)/readtone"
xcrun clang -Wall -Werror -I"$native" -O2 -framework CoreAudio -framework CoreFoundation \
  installer/macos/microphone/readtone.c "$native/microphone-mac.c" -o "$EVANI_LINK_MAC_TEST_READER"
cargo test --locked --release --target aarch64-apple-darwin -p link-agent \
  --features link-agent/preview,link-agent/isolated-desktop-test \
  --test product_loopback installed_call_input -- --ignored --nocapture
```

Rebuild the shipping app with `build.sh` before distribution. The production agent leaves out synthetic inputs, test routes and temporary keys.

### Windows capture driver

The Windows app can share a physical microphone with a paired computer and preview a remote mic without any extra installation. A Windows **receiving** app needs the Evani.Link capture device. Until the signed package is available, the UI explains the limitation and the setup helper cannot install anything.

1. For a driver build, use Visual Studio with the matching Windows 11 SDK and WDK 10.0.26100, KMDF 1.33 and ACX 1.1. The target is x64 Windows 11 22H2 or later. From a developer shell run `msbuild link\installer\windows\microphone\EvaniLinkMicrophone.vcxproj /t:Build /p:Configuration=Release /p:Platform=x64`. Inspect `link\target\mic-wdk`. The standalone `test.c` exercises the queue and lease on generated input without loading a driver.
2. Validate the package and obtain a [Microsoft production signature](https://learn.microsoft.com/en-us/windows-hardware/drivers/install/kernel-mode-code-signing-policy--windows-vista-and-later-). Keep the returned `EvaniLinkMicrophone.inf`, `EvaniLinkMicrophone.sys` and `EvaniLinkMicrophone.cat` together, unchanged. No unsigned kernel binary is distributed.
3. Set `EVANI_MIC_SIGNED_DIR` to that folder with `signtool.exe` on PATH and run `./build-windows.ps1 -LongMediaTest`. The build checks both files against the catalog with SignTool's kernel policy before embedding them in the setup helper. Setup accepts no external driver path.
4. On a Windows test PC, check cancellation, approval, repeat setup, a real shared-mode call app and device removal. Check that unplugging either selected device causes silence, a stale producer expires, and closing the last app releases capture. Test Both computers and Follow mouse on each pairing, with the physical mouse connected to each side in turn.

The Windows native driver requires validation on Windows. The queue checks and a successful compile alone cannot establish that the audio engine publishes the endpoint.

## Publish a paired update

Use a fresh stable app build number in link/APP_VERSION, the Mac and Windows packaging scripts, About and the setup text. Keep the protocol version independent. Build and verify both targets from the same commit. The Mac build checks a private AppKit pasteboard, image preview and paired release handling. On a disposable GitHub-hosted Mac it also tests the overlay and verifies an actual file written by the shipping receiver to the runner’s Desktop. Run the Windows real-input suite with node link/scripts/sandbox-input-test.mjs --release on a machine with Windows Sandbox.

The official Windows signing account stores its Ed25519 signing key outside the checkout under LocalAppData in EvaniBuilds/Private/evani-link-releases-v1.dpapi. It is protected for that Windows user. Back up the signing identity securely. Never put the private key in a package, source control or CI log. The public verification key ships in link/crates/link-updater/release-key.hex. A different publisher must use their own key and update origin.

Put the complete archives in a clean release directory. Name them Evani-Link-Codex-VERSION-Windows-x64.zip and Evani-Link-Codex-VERSION-macOS-Apple-Silicon.zip. Run link/scripts/sign-release.ps1 -Directory with that directory. Publish both ZIPs, both SHA-256 files and both evani-link-PLATFORM.txt manifests together under the immutable GitHub tag vVERSION. Check the downloaded asset digests and run each platform’s evani-link-updater --verify with its manifest and archive before promoting a release. The updater never accepts an arbitrary peer executable. During a swap the previous build remains beside the app or Windows bin directory. On Mac, the new tray asks the updater to finish recovery only after connecting to the agent. The helper archives the previous app, extracts it for signature and version checks, and retains one `previous.zip` in `~/Library/Caches/EvaniLinkUpdates/<installation ID>/`. This cache can be cleared by macOS. Interrupted swaps keep the original recovery directory beside the app. Older signed releases are also available on GitHub.
