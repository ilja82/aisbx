# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of a Claude Code workload in bare mode: claude-litellm's, but for the marker, the flavor
# label and the bare switch (core/src/kits.rs, every_local_kit_is_its_twin).
FROM docker/sandbox-templates:claude-code-docker@sha256:4a94d9144a70df744fd9247e0c365a14cfb97024afab8db7597c8ba3e0637642

COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# npm 10, the line Node 22 ships, in place of Ubuntu's npm 9.2.0 (docs/kits.md, *npm in the
# workloads*). The build's version: scripts/pin_images.py refreshes it within its major.
ARG NPM_VERSION=10.9.11
RUN npm install -g "npm@${NPM_VERSION}" \
 && npm cache clean --force \
 && hash -r \
 && test "$(npm --version)" = "${NPM_VERSION}"

# Mount points for the session volumes and the shared skills store.
RUN mkdir -p /home/agent/.claude/projects /home/agent/.claude/sessions /home/agent/.claude/todos \
      /home/agent/.claude/shell-snapshots /home/agent/.claude/statsig \
      /home/agent/.local/share/aisbx/skills-store

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_CLAUDE_BARE_LOCAL=1
# Set by sbx's built-in `claude` agent; tools check it.
ENV IS_SANDBOX=1
ENV ENABLE_TOOL_SEARCH=true \
    CLAUDE_CODE_ENABLE_AWAY_SUMMARY=0

# Bare mode, as `claude --bare`: no hooks, plugins or CLAUDE.md, three tools, a short prompt.
ENV CLAUDE_CODE_SIMPLE=1

# Telemetry and other non-essential traffic, off. docs/network.md, *Telemetry and non-essential
# traffic*, says what each switch stops. Keep the single switches next to the umbrella variable:
# a release can narrow the umbrella.
ENV CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    DISABLE_TELEMETRY=1 \
    DISABLE_ERROR_REPORTING=1 \
    DISABLE_FEEDBACK_COMMAND=1 \
    DISABLE_BUG_COMMAND=1 \
    CLAUDE_CODE_DISABLE_FEEDBACK_SURVEY=1 \
    DISABLE_GROWTHBOOK=1 \
    DO_NOT_TRACK=1
# Stops background updates only; an explicit `claude update` still runs.
ENV DISABLE_AUTOUPDATER=1
# Not set on purpose: CLAUDE_CODE_DISABLE_OFFICIAL_MARKETPLACE_AUTOINSTALL (see docs/agents.md,
# *Plugins and the official marketplace*).

# sbx reads this label as the image's agent.
LABEL com.docker.sandboxes.flavor="claude-bare-local"

# The flag `sbx run claude` passes: the sandbox is the isolation boundary, and a permission prompt
# would block a headless run.
ENTRYPOINT ["claude", "--dangerously-skip-permissions"]
