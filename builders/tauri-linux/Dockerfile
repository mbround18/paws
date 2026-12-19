# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for Tauri apps on Linux (deb/rpm/AppImage bundling). Rust +
# Node (via NodeSource — the official Node image doesn't ship `cargo`, so
# it's simpler to add Node to a Rust base than the reverse) + the GTK/WebKit
# libraries the Tauri Linux backend links against, per
# https://tauri.app/start/prerequisites/#linux. Built through Dagger, not
# `docker build` directly — see builders/README.md.
#
# `xdg-utils` (for `xdg-open`) is required by Tauri's AppImage bundler even
# in a non-interactive build — a real bug this Dockerfile exists to have
# already hit and fixed once, not something every CI run should discover
# itself.

FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85

ARG NODE_MAJOR=24

# `docker-clean` (in every Debian/Ubuntu base image) deletes the .deb archives
# after each apt run, which would leave the cache mount below permanently
# empty -- see builders/README.md for the measurement.
RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    rm -f /etc/apt/apt.conf.d/docker-clean && \
    echo 'Binary::apt::APT::Keep-Downloaded-Packages "true";' \
        > /etc/apt/apt.conf.d/keep-cache && \
    apt-get update -qq && \
    DEBIAN_FRONTEND=noninteractive apt-get -y upgrade && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        curl ca-certificates && \
    install -d -m 0755 /etc/apt/keyrings && \
    # Import the downloaded key file into a throwaway keyring and export only
    # NodeSource's pinned fingerprint, so a key appended to the file can never
    # reach apt's trust; then check the result holds exactly that one key.
    export GNUPGHOME="$(mktemp -d)" && \
    curl -fsSL https://deb.nodesource.com/gpgkey/nodesource-repo.gpg.key \
        | gpg --batch --quiet --import && \
    gpg --batch --export 6F71F525282841EEDAF851B42F59B5F99B1BE0B4 \
        > /etc/apt/keyrings/nodesource.gpg && \
    gpg --show-keys --with-colons /etc/apt/keyrings/nodesource.gpg \
        | awk -F: '$1=="pub"{n++} $1=="fpr"&&!f{f=$10} END{exit !(n==1 && f=="6F71F525282841EEDAF851B42F59B5F99B1BE0B4")}' && \
    rm -rf "$GNUPGHOME" && unset GNUPGHOME && \
    echo "deb [signed-by=/etc/apt/keyrings/nodesource.gpg] https://deb.nodesource.com/node_${NODE_MAJOR}.x nodistro main" \
        > /etc/apt/sources.list.d/nodesource.list && \
    apt-get update -qq && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        nodejs \
        libwebkit2gtk-4.1-dev \
        libappindicator3-dev \
        librsvg2-dev \
        patchelf \
        build-essential \
        file \
        xdg-utils

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately: BUILDER_CREATED
# changes on every single release, and BuildKit's cache invalidates every
# layer *after* the one whose inputs changed — put this LABEL before the
# apt-get layer above (by far the slowest step here) and every release
# would fully re-download and reinstall Node + the GTK/WebKit toolchain
# from scratch, even though nothing about it actually changed (verified
# directly against builders/linux-gnu, the same pattern this follows).
ARG BUILDER_VERSION=0.0.0
ARG BUILDER_REVISION=unknown
ARG BUILDER_CREATED=unknown

LABEL org.opencontainers.image.title="paws-builder-tauri-linux" \
      org.opencontainers.image.description="Rust + Node builder for Tauri apps on Linux (deb/rpm/AppImage bundling)" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="tauri-linux"
