# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Image of the jdk25 mixin: Eclipse Temurin JDK 25 at /opt/jdk-25, its binaries linked into
# /usr/local/bin, which is on every image's PATH.
FROM docker.io/sbx/shell-image:latest@sha256:360a42dd44d5b2c374e5bcdfd3aad33f0ce806d747240a50162266fbec38ecbc AS build
USER root
ARG TARGETARCH
RUN set -eu; \
    JDK_TAG="jdk-25.0.5.1%2B2"; \
    case "$TARGETARCH" in \
      amd64) TARBALL="OpenJDK25U-jdk_x64_linux_hotspot_25.0.5.1_2.tar.gz"; \
             SHA256="760f91b22c3efc9bd1b64ff950598231be82928cc807e30691a0e7a2995a62c0" ;; \
      arm64) TARBALL="OpenJDK25U-jdk_aarch64_linux_hotspot_25.0.5.1_2.tar.gz"; \
             SHA256="c37879e0d08eeb1baa69fcbb7758cd455b7b1c0ceab1e2a136ccb1713c530984" ;; \
      *) echo "unsupported arch: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    curl --proto '=https' --tlsv1.2 -fsSL -o /tmp/jdk.tgz \
      "https://github.com/adoptium/temurin25-binaries/releases/download/${JDK_TAG}/${TARBALL}"; \
    echo "${SHA256}  /tmp/jdk.tgz" | sha256sum -c -; \
    mkdir -p /out/opt/jdk-25 /out/usr/local/bin; \
    tar -C /out/opt/jdk-25 --strip-components=1 -xzf /tmp/jdk.tgz; \
    for f in /out/opt/jdk-25/bin/*; do ln -s "/opt/jdk-25/bin/${f##*/}" "/out/usr/local/bin/${f##*/}"; done; \
    /out/opt/jdk-25/bin/java -version

FROM scratch
COPY --from=build /out/ /

# Marker: tells a process INSIDE the sandbox that this kit is on it (sbx exposes the kit list to
# the host only). See kits/statusline/statusline.dockerfile for why, and who reads it.
ENV SBX_KIT_JDK25=1
ENV JAVA_HOME=/opt/jdk-25
