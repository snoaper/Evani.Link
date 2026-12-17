# syntax=docker/dockerfile:1
#
# Evani.Link introductions server images (BUILD-PLAN M11a). Two targets:
#
#   relay    iroh-relay at exactly 1.4.1, the version matching the app's Iroh 1.4.1
#            (MIT OR Apache-2.0, n0-computer; credit in link/CREDITS.md).
#   access   evani-link-access, the relay's access check (link/crates/link-access).
#
# Build context is the link/ folder (this file's parent), for example:
#   docker build -f hints/Dockerfile --target relay  -t evani-link-relay:iroh-relay-1.4.1 .
#   docker build -f hints/Dockerfile --target access -t evani-link-access:0.2.0 .
# deploy.sh does this. hints/Dockerfile.dockerignore keeps target/ and other large
# folders out of the context.
#
# Both images run as a non-root user, with only their configuration mounted from the
# host (deploy.sh adds --read-only, --cap-drop ALL and host networking).
#
# Pinning. The Rust image matches link/rust-toolchain.toml (1.99.1) and iroh-relay is
# built from crates.io with its own Cargo.lock (--locked), so the relay build is
# reproducible. At deploy time, pin the two base images by digest as well: run
#   docker buildx imagetools inspect rust:1.99.1-slim-trixie
#   docker buildx imagetools inspect debian:trixie-slim
# and pass the digests, e.g.
#   --build-arg RUST_IMAGE=rust:1.99.1-slim-trixie@sha256:<digest>
#   --build-arg RUNTIME_IMAGE=debian:trixie-slim@sha256:<digest>
# (deploy.sh --rust-image/--runtime-image do the same). Alternative to building the
# relay: n0's published image, pinned by digest, e.g.
#   docker buildx imagetools inspect n0computer/iroh-relay:v1.4.1
# then use n0computer/iroh-relay@sha256:<digest> instead of the relay target; check
# that it runs as non-root and keep the same mounts.

ARG RUST_IMAGE=rust:1.99.1-slim-trixie
ARG RUNTIME_IMAGE=debian:trixie-slim

# ---- iroh-relay 1.4.1, built from crates.io --------------------------------------
FROM ${RUST_IMAGE} AS relay-build
# The exact command checked on the development PC (link/docs/milestones/M11a.md).
RUN cargo install iroh-relay@1.4.1 --locked --features server --root /out \
 && /out/bin/iroh-relay --version

# ---- evani-link-access, built from this workspace --------------------------------
FROM ${RUST_IMAGE} AS access-build
# The image's toolchain is the pinned one; skip rust-toolchain.toml's extra Apple
# targets, which only the Mac type-check needs.
ENV RUSTUP_TOOLCHAIN=1.99.1
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p link-access --bin evani-link-access \
 && install -D -m 0755 target/release/evani-link-access /out/bin/evani-link-access

# ---- relay runtime ----------------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS relay
# Package versions come from the (digest-pinned) base image's Debian release; pinning
# exact package versions here would break the build at every Debian point release.
# hadolint ignore=DL3008
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates libcap2-bin \
 && rm -rf /var/lib/apt/lists/*
COPY --from=relay-build /out/bin/iroh-relay /usr/local/bin/iroh-relay
# Iroh's licences (MIT, Apache-2.0, and the BSD-3 notice it requires) go with the binary.
COPY third-party/iroh/ /usr/share/doc/iroh-relay/
# Ports 80 and 443 without running as root: give the one binary the one capability it
# needs (the container adds NET_BIND_SERVICE to its bounding set, nothing else).
RUN setcap cap_net_bind_service=+ep /usr/local/bin/iroh-relay \
 && apt-get purge -y libcap2-bin && apt-get autoremove -y \
 && groupadd --system --gid 10001 relay \
 && useradd --system --uid 10001 --gid relay --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin relay \
 && install -d -o relay -g relay -m 0700 /var/lib/iroh-relay/certs \
 && install -d -m 0755 /etc/iroh-relay
USER 10001:10001
# Warnings and errors only: no per-connection lines, so no record of who talks to
# whom (SPEC 7.4). Raise to info or debug only while chasing a fault.
# NO_COLOR: plain text in the journal (tracing-subscriber honours it).
ENV RUST_LOG=warn \
    NO_COLOR=1
# Let's Encrypt certificates and account; a Docker volume, so restarts reuse them.
VOLUME ["/var/lib/iroh-relay/certs"]
EXPOSE 80/tcp 443/tcp 7842/udp
ENTRYPOINT ["/usr/local/bin/iroh-relay", "--config-path", "/etc/iroh-relay/relay.toml"]

# ---- access-check runtime ---------------------------------------------------------
FROM ${RUNTIME_IMAGE} AS access
COPY --from=access-build /out/bin/evani-link-access /usr/local/bin/evani-link-access
RUN groupadd --system --gid 10002 access \
 && useradd --system --uid 10002 --gid access --no-create-home --home-dir /nonexistent \
      --shell /usr/sbin/nologin access \
 && install -d -m 0755 /etc/evani-link-access
USER 10002:10002
ENV EVANI_LINK_ACCESS_LISTEN=127.0.0.1:3341 \
    EVANI_LINK_ACCESS_LOG=info \
    NO_COLOR=1
ENTRYPOINT ["/usr/local/bin/evani-link-access"]
