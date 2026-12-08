# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the opencode-local workload: opencode-litellm's, but for the marker and the flavor label
# (core/src/kits.rs, every_local_kit_is_its_twin).
FROM docker.io/sbx/shell-docker-image:latest@sha256:480af6c875caf621f38003f9c64abb2b52c85b0f60f215eb36387ed5109ad4b9

COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# npm 10, the line Node 22 ships, in place of Ubuntu's npm 9.2.0 (docs/kits.md, *npm in the
# workloads*). The build's version: scripts/pin_images.py refreshes it within its major.
ARG NPM_VERSION=10.9.11
RUN npm install -g "npm@${NPM_VERSION}" \
 && npm cache clean --force \
 && hash -r \
 && test "$(npm --version)" = "${NPM_VERSION}"

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_OPENCODE_LOCAL=1

# The update range: an npm range of OpenCode 2.x's package. files/opencode/update.sh and the
# dashboard's pre-start update read it. How to bump it: docs/agents.md, *OpenCode*.
ENV OPENCODE_LITELLM_VERSION=2

# The build's exact version, within that range: scripts/pin_images.py refreshes it.
ARG OPENCODE_BUILD_VERSION=2.4.5
RUN npm install -g "@opencode/cli@${OPENCODE_BUILD_VERSION}" \
 && npm cache clean --force \
 && opencode --version \
 && mkdir -p /home/agent/.config/opencode /home/agent/.local/share/aisbx/skills-store

# OpenCode's privacy and update knobs are config keys (core/assets/opencode-litellm.json); this is
# the update switch by another route.
ENV OPENCODE_DISABLE_AUTOUPDATE=true

# sbx reads this label as the image's agent.
LABEL com.docker.sandboxes.flavor="opencode-local"

# No flags: auto-approve lives in the generated config, so a session started with `sbx exec` is the
# same session.
ENTRYPOINT ["opencode"]
