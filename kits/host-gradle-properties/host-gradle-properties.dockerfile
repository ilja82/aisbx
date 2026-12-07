# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
FROM scratch
COPY --chmod=0755 files/ /usr/local/lib/aisbx/

# See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_HOST_GRADLE_PROPERTIES=1
