# Evani.Link Camera for Mac call apps

**Development branch.** The default Mac preview can send video and display a paired camera inside Link. Only the opt-in signed build includes the system camera. Its native code and isolated transport tests run on Apple silicon. Activation, access from a signed helper and video in a real call app still need validation on a provisioned test Mac.

## Try it on a signed test Mac

1. Install the signed and notarized app in `/Applications/Evani.Link.app`. Open the copy in Applications. Pair the source computer as usual.
2. On the source, choose **Share from**, select the receiver and enable **Camera**. A Windows PC or a Mac can supply the picture. Microphone access is independent.
3. On the Mac, choose **Use from**, select the source and open **Use in Zoom, Discord or other apps**. Choose **Set up camera** once. Review the macOS prompt. If approval is pending, follow System Settings and choose **Check again**. If macOS asks for a restart, finish at the next restart.
4. Choose **Use for calls** and select **Evani.Link Camera** in the call app. Quit and reopen the call app if it loaded the device list before activation. Link remembers the selected computer for this agent session only.
5. Close the camera in every call app to stop the request. To stop sharing at the source, turn **Camera** off for that computer. Ending the source or disconnecting it leaves a black picture. Link never selects another computer automatically on Mac.

## Build and sign

Follow [the native Mac build guide](../../../../BUILD.md). Use a Mac with Developer ID Application and Installer identities from the same team. Keep profile files and private keys outside the source tree. Prepare the Developer ID provisioning profile for `app.evani.link` with the System Extension installation capability. Use the same team for `app.evani.link.camera`. The extension and host share the macOS app group `TEAMID.app.evani.link` and the extension declares `TEAMID.app.evani.link.camera` as its Mach service. The build obtains the team from the app profile.

Set these variables in the build environment.

| Variable | Value |
| --- | --- |
| `EVANI_MAC_CAMERA` | `1` to include the system camera |
| `EVANI_MAC_SIGN_IDENTITY` | Developer ID Application identity for Link and its helpers |
| `EVANI_MAC_INSTALLER_IDENTITY` | Developer ID Installer identity for the bundled microphone package |
| `EVANI_MAC_APP_PROFILE` | Absolute path to the Developer ID profile for the host |
| `EVANI_MAC_CAMERA_PROFILE` | Optional absolute path to the matching extension profile if used by the team |

Run `bash link/installer/macos/build.sh` at the repository root with a fresh output directory. The script runs the camera tests with generated images, signs the extension before the app and verifies the identifier, team, signed entitlements and profile certificate. It never submits an activation request. Complete Apple notarization and verify the resulting package before distribution. Keep the team, bundle identifiers and device IDs stable across upgrades. Increase the build number for a replacement. Preserve the previous production app for the upgrade check in the build guide.

Without `EVANI_MAC_CAMERA=1` the build runs the native tests and leaves out the extension and the installation entitlement. An ad hoc build cannot opt in. Never disable system protections to test this branch.

## How video reaches a call

The sandboxed extension provides one 1280 × 720, 30 fps NV12 camera. It has no network or physical camera entitlement. A reader opens its source stream. The companion writer checks the device UID, owning extension and the read-only `elrq` demand property on the sink stream. The extension checks the writer’s signing identifier and Apple team. The local agent requests video only for the chosen paired computer while a reader is present. It decodes bounded JPEG images on the Mac and retains only one pending frame. The extension rejects samples from an earlier session and returns black when the most recent writer timestamp is 250 ms old.

## Tests and release checks

Run `bash link/installer/macos/camera/build.sh` to test the provider, client queue, image orientation, approval state and package metadata without registering a device. The full Mac build also tests selection, encrypted delivery and revocation between isolated agents with a simulated call client. These tests use no physical camera or live pairing.

Before making a release, verify all of the following on a signed installation.

- Decline setup and verify that preview still works. Approve a subsequent request through macOS and check for a single Evani.Link Camera after activation. Repeat with a newer signed build.
- Confirm that Core Media I/O reports `app.evani.link.camera` as the device’s extension, that `elrq` changes when readers open and close, and that the sandbox permits the writer signature check. Keep unknown providers and writers blocked.
- Try both a Windows and a Mac sender. Start with two paired senders that share a visible name. Confirm that only the chosen computer is requested. Reopen Link and verify that it waits for a new source selection.
- Check a real call app with two readers. Close one and verify that the other keeps receiving frames. Revoke the grant, disconnect the source and quit Link separately. Verify black video, no fallback to another computer, no lingering capture and no change to microphone or speaker settings.

See Apple’s [camera extension guide](https://developer.apple.com/documentation/coremediaio/creating-a-camera-extension-with-core-media-i-o), [system extension requirements](https://developer.apple.com/documentation/systemextensions), [app group naming](https://developer.apple.com/documentation/bundleresources/entitlements/com.apple.security.application-groups) and [code signing requirements](https://developer.apple.com/documentation/technotes/tn3127-inside-code-signing-requirements).
