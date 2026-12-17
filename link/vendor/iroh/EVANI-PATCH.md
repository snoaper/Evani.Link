# Iroh 1.4.1, patched for Evani.Link

This folder is the published `iroh` 1.4.1 crate from crates.io (n0-computer,
https://github.com/n0-computer/iroh), licensed MIT OR Apache-2.0. Its licence
files are kept here: `LICENSE-MIT`, `LICENSE-APACHE` and the BSD-3 notice
`LICENSE-BSD3` that ships inside `iroh`. Evani.Link uses it through
`[patch.crates-io]` in `link/Cargo.toml`.

## Why

Release builds (`link-core/release-hints`) never use n0's public relays, but
iroh 1.4.1 always links its default relay maps (`defaults::prod` and
`defaults::staging`) because `RelayMode::relay_map` matches on them. Their host
names (`*.relay.n0.iroh.link`, `*.staging-relay.n0.iroh.link`) were left in the
release programs as unused text (BUILD-PLAN M11a check 1). Iroh 1.4.1 has no
feature or setting that drops them.

## What changed (the whole patch)

1. `Cargo.toml`: a new feature `no-n0-relays = []` (off by default).
2. `src/endpoint.rs`, `RelayMode::relay_map`: with `no-n0-relays` on,
   `RelayMode::Default` and `RelayMode::Staging` give `RelayMap::empty()` instead
   of n0's maps, so the maps (and their host names) are not linked.
3. Removed the crate's own `Cargo.lock` and the crates.io marker files; added
   `LICENSE-MIT`, `LICENSE-APACHE` (copied from `link/third-party/iroh/`) and this
   note.
4. Evani.Link 0.6.2 ("Same network only" closes the router's port mapping at
   once): `Endpoint::release_port_mapping` (`src/endpoint.rs`), its
   `EndpointInner::release_port_mapping` and the actor message
   `ActorMessage::ReleasePortMapping` (`src/socket.rs`). The actor calls the port
   mapper's own `deactivate()` (the call iroh itself makes when its socket shuts
   down mid-run): the current mapping is released on the router and the local port
   is forgotten, so no later run asks for a new one. Iroh 1.4.1 has no public way
   to stop port mapping on a running endpoint; closing the endpoint drops the port
   mapper without releasing the mapping. Marked `EVANI PATCH` in the source.

Nothing else differs from the published 1.4.1 source. Test builds do not turn the
feature on and behave exactly as upstream (n0's relays for introductions only).

## Checks

- `node link/scripts/scan-release.mjs` fails if any `iroh.link` host name is in
  the release-hints programs.
- `cargo test -p link-core --features release-hints --lib` (`intro` tests): the
  compiled settings have no n0 relays and `RelayMode::Default` is empty.

## Moving to a newer Iroh

Check whether the new version puts the defaults behind a feature. If it does,
delete this folder and the `[patch.crates-io]` entry and use that feature. If not,
copy the new crate here and repeat the edits above (2 and 4; drop 4 if the new
version can stop port mapping on a running endpoint, and use that).
