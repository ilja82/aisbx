# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the ponytail mixin: the pinned npm package at /opt/ponytail (root-owned, so read-only for
# the agent), the activation hook and the marker. To bump, change VERSION and SHA256 together.
FROM docker.io/sbx/shell-image:latest@sha256:360a42dd44d5b2c374e5bcdfd3aad33f0ce806d747240a50162266fbec38ecbc AS build
USER root
RUN set -eu; \
    VERSION=5.4.0; \
    SHA256=a16a13519dbc4f220d54adccc2c12399ce9118a815f7c933dd6abdb2fdd2f8f7; \
    curl --proto '=https' --tlsv1.2 -fsSL -o /tmp/ponytail.tgz \
      "https://registry.npmjs.org/@dietrichgebert/ponytail/-/ponytail-${VERSION}.tgz"; \
    echo "${SHA256}  /tmp/ponytail.tgz" | sha256sum -c -; \
    mkdir -p /out/opt/ponytail; \
    tar -xzf /tmp/ponytail.tgz -C /out/opt/ponytail --strip-components=1; \
    test -f /out/opt/ponytail/.opencode/plugins/ponytail.mjs; \
    chown -R 0:0 /out/opt/ponytail

FROM scratch
COPY --from=build /out/ /
COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_PONYTAIL=1
