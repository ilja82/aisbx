# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the rust mixin: the Rust toolchain at /opt/rust, its binaries linked into /usr/local/bin,
# and the linker hook. Version and digests: https://static.rust-lang.org/dist/channel-rust-stable.toml
# of 2026-11-27, the `hash` of each component's .tar.gz.
FROM docker.io/sbx/shell-image:latest@sha256:360a42dd44d5b2c374e5bcdfd3aad33f0ce806d747240a50162266fbec38ecbc AS build
USER root
ARG TARGETARCH
RUN <<'SH'
set -eu
DIST="https://static.rust-lang.org/dist/2026-11-27"
V="1.100.1"
case "$TARGETARCH" in
  amd64)
    T="x86_64-unknown-linux-gnu"
    SUMS="rustc:11c38d8d8e935a7ad871227d51053eb7f8d0a9e3c998b6f500d7ad35eb4120d9
cargo:965d154ea193f8f446482b627bf636690923ea05acebc95a54ffc9545065ed96
rust-std:ceaa1fd4662ec04a1d3008f3d4bfe9f781773ae6e25eedb3419b348a72a9db40
clippy:ff6f7b4a63c62382e26d5cf7c85e73d95a53014851086034aa0ed1c0cf815160
rustfmt:e73a3fd54bc05f9924f8ba7307409aede3ce58752f70f58582ed6f2e0f44cb16"
    ;;
  arm64)
    T="aarch64-unknown-linux-gnu"
    SUMS="rustc:c7d99abaedc213b0d0f2671d1fab706547e54f88f1682d62d777f2cca80fd751
cargo:f5093f119f1390caea4acbc7d97476e53b88f959964ebfe57718773c7ed693b7
rust-std:49d26d5591cb129588397dfb4fd3156206a9f5ab8323bb189533536f0fc88ba0
clippy:fb0a050057051b2a507b8f1bc63f994bb096ff96c2796e1365911fac5ca19868
rustfmt:06258630c287f2eec499aa6d4bee8c5ad0f74540454b241efa58520990174492"
    ;;
  *)
    echo "unsupported arch: $TARGETARCH" >&2
    exit 1
    ;;
esac
WORK="$(mktemp -d)"
for entry in $SUMS; do
  comp="${entry%%:*}"
  sum="${entry#*:}"
  file="${comp}-${V}-${T}.tar.gz"
  curl --proto '=https' --tlsv1.2 -fsSL -o "$WORK/$file" "$DIST/$file"
  echo "${sum}  $WORK/$file" | sha256sum -c -
  tar -C "$WORK" -xzf "$WORK/$file"
  "$WORK/${comp}-${V}-${T}/install.sh" --prefix=/opt/rust --disable-ldconfig >/dev/null
  rm -rf "$WORK/$file" "$WORK/${comp}-${V}-${T}"
done
rm -rf "$WORK"
mkdir -p /out/usr/local/bin
for f in /opt/rust/bin/*; do ln -s "/opt/rust/bin/${f##*/}" "/out/usr/local/bin/${f##*/}"; done
/opt/rust/bin/rustc --version
/opt/rust/bin/cargo --version
SH

FROM scratch
COPY --from=build /opt/rust /opt/rust
COPY --from=build /out/ /
COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_RUST=1
# Linux build output stays in the sandbox: in the workspace it would mix with the host's own target/.
ENV CARGO_TARGET_DIR=/home/agent/.cache/cargo-target
