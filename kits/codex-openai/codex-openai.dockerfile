# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the codex-openai workload: Docker's shell image with Docker Engine, Codex from npm, this
# repo's hooks and Codex's system config.
FROM docker.io/sbx/shell-docker-image:latest@sha256:480af6c875caf621f38003f9c64abb2b52c85b0f60f215eb36387ed5109ad4b9

COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# npm 10, the line Node 22 ships, in place of Ubuntu's npm 9.2.0 (docs/kits.md, *npm in the
# workloads*). The build's version: scripts/pin_images.py refreshes it within its major.
ARG NPM_VERSION=10.9.11
RUN npm install -g "npm@${NPM_VERSION}" \
 && npm cache clean --force \
 && hash -r \
 && test "$(npm --version)" = "${NPM_VERSION}"

# Into the agent-owned prefix NPM_CONFIG_PREFIX names, so `codex update` can replace it. The build's
# version: scripts/pin_images.py refreshes it.
ARG CODEX_VERSION=0.174.0
RUN npm install -g "@openai/codex@${CODEX_VERSION}" \
 && npm cache clean --force \
 && codex --version

# Analytics, the feedback upload and the startup update check, off. Codex has no environment variable
# for them, and files/codex/seed.sh writes ~/.codex/config.toml, so they go into the system layer below it.
USER root
RUN mkdir -p /etc/codex && cat > /etc/codex/config.toml <<'TOML'
# Written by the codex-openai kit (aisbx). System layer: ~/.codex/config.toml wins for every
# key it sets itself.
check_for_update_on_startup = false

[analytics]
enabled = false

[feedback]
enabled = false
TOML
RUN chmod 0644 /etc/codex/config.toml
USER agent
RUN mkdir -p /home/agent/.codex /home/agent/.agents /home/agent/.local/share/aisbx/skills-store

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_CODEX_OPENAI=1

# sbx reads this label as the image's agent.
LABEL com.docker.sandboxes.flavor="codex-openai"

# What `sbx run codex` launches: the sandbox is the isolation boundary.
ENTRYPOINT ["codex", "--dangerously-bypass-approvals-and-sandbox"]
