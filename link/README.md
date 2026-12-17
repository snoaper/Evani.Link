# Evani Link workspace

See [setup](../README.md) and [build instructions](../BUILD.md).

| Crate | What it holds | Milestone |
|---|---|---|
| `link-proto` | Messages on the link (protocol 1 for the spike, protocol 2 for the product), framing, close codes | M1 |
| `link-trust` | Device key and key store, pairing code, SPAKE2 pairing, paired list, roster | M1, M2, M8 |
| `link-entitlement` | Account proof and Premium claim formats, verification, lapse policy, preview source | M5 |
| `link-core` | Endpoint, introductions setting, path gate, firewall check, sessions, discovery, connection log | M1, M2, M11a |
| `link-transfer` | Chunked, resumable, checked transfers | M6 |
| `link-jobs` | Reports, offers, job runner, sandbox, job types | M7 |
| `link-update` | Release manifest checks, update courier | M9 |
| `link-api` | Local control API (named pipe / Unix socket) | M4 |
| `link-modules` | The link as two transports (home network, internet) behind one interface, and every feature (keyboard and mouse, files, screen, camera and microphone, clipboard, jobs, project sync) as a module run as one fault-contained instance per transport; pairing and trust stay the shared core | Restructure after 0.6.5 |
| `link-agent` | `evani-link-agent`, the background agent; its feature code lives in `src/modules/<module>` | M3 |
| `link-updater` | `evani-link-updater` | M9b |
| `link-cli` | `evani-link`: agent commands, and the spike's commands as `diag ...` | M1, M4 |
| `link-codex` | Codex MCP server for authorized desktop actions, file transfers and registered jobs | 0.7.0 |
| `link-tray` | Tray / menu-bar app and window (Tauri 2) | M10 |
| `link-release` | `evani-link-release`: release keys and manifest signing | M9a |
| `link-access` | `evani-link-access`: the introductions server's access check | M11a |

## Compatibility

The controller and each paired computer must run the same workspace version.
The build date and commit shown in About identify the build. They do not
affect the pairing check.

## Licences

Evani.Link is available under the MIT license in the repository root. Third-party credits are in
`CREDITS.md` and the licence texts in `third-party/`; `cargo deny check licenses` keeps
every dependency inside the allow list in `deny.toml`.
