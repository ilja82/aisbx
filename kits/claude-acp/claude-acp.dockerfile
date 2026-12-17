# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the claude-acp mixin: a pinned @agentclientprotocol/claude-agent-acp with its own Node 22
# in /usr/local/lib/aisbx/claude-acp, and the launcher /usr/local/bin/aisbx-acp that `aisbx step`
# runs. Installed without the optional packages: they are the adapter's own Claude Code binaries,
# and the launcher points the adapter at the workload's Claude Code instead.
FROM docker.io/library/node:22-bookworm-slim@sha256:bb1bfa8eeb0ecbb463fc52f1b689d147b73f53cc57ab6cf0d22eb27504e27070 AS build
ARG ACP_VERSION=0.115.1
RUN set -eu; \
    d=/out/usr/local/lib/aisbx/claude-acp; \
    mkdir -p "$d"; \
    npm install --prefix "$d/pkg" --omit=optional --no-audit --no-fund --ignore-scripts \
      "@agentclientprotocol/claude-agent-acp@${ACP_VERSION}"; \
    cp /usr/local/bin/node "$d/node"; \
    test -f "$d/pkg/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"; \
    "$d/node" --version

FROM scratch
COPY --from=build /out/ /
COPY --chmod=0755 files/ /usr/local/lib/aisbx/
COPY --chmod=0755 files/claude-acp/aisbx-acp /usr/local/bin/aisbx-acp

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_CLAUDE_ACP=1
