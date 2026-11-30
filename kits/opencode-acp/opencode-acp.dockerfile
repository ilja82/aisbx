# syntax=docker/dockerfile:1
# Image of the opencode-acp mixin: only the launcher /usr/local/bin/aisbx-acp that `aisbx step`
# runs. The adapter is the workload's OpenCode itself (`opencode acp`), at the version the
# backend kit installs.
FROM scratch
COPY --chmod=0755 files/ /usr/local/lib/aisbx/
COPY --chmod=0755 files/opencode-acp/aisbx-acp /usr/local/bin/aisbx-acp

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_OPENCODE_ACP=1
