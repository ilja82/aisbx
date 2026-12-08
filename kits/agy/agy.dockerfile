# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the agy workload: docker/sbx-kits-contrib's Antigravity image, shell-docker plus agy.
FROM docker.io/sbx/antigravity-image:latest@sha256:c391917a5805922658597c5efb51dca1533c49cb0090a33504e353ed1d08ecfe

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
ENV SBX_KIT_AGY=1
# Opens agy's sign-in URL in the host browser, through the sbx templates' xdg-open shim.
ENV BROWSER=xdg-open

# sbx reads this label as the image's agent.
LABEL com.docker.sandboxes.flavor="agy"

# By absolute path, so the launch does not depend on PATH. The flag is the session `sbx run` would
# open: the sandbox is the isolation boundary.
ENTRYPOINT ["/home/agent/.local/bin/agy"]
CMD ["--dangerously-skip-permissions"]
