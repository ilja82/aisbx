# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the pi-local workload: pi-litellm's, but for the marker and the flavor label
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

# Pi's find tool runs fd (Ubuntu's fdfind); the image has rg but no fd.
USER root
RUN apt-get update \
    && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends fd-find \
    && rm -rf /var/lib/apt/lists/*
USER agent

# The build's exact version: scripts/pin_images.py refreshes it. The install hook updates to the latest.
ARG PI_VERSION=1.10.0
RUN sh /usr/local/lib/aisbx/pi/update.sh build "${PI_VERSION}"

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_PI_LOCAL=1

# Pi's network switches (Pi's docs/environment-variables.md): no version check, no install
# telemetry, no automatic network activity.
ENV PI_SKIP_VERSION_CHECK=1 \
    PI_TELEMETRY=0 \
    PI_OFFLINE=1

# sbx reads this label as the image's agent.
LABEL com.docker.sandboxes.flavor="pi-local"

# By absolute path, so the launch does not depend on PATH. No flag: Pi has no approval prompts.
ENTRYPOINT ["/home/agent/.local/bin/pi"]
