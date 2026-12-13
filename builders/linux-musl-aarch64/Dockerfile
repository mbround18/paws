# syntax=docker/dockerfile:1.29
#
# Builder for aarch64-unknown-linux-musl. Based on messense/rust-musl-cross —
# see linux-musl-x86_64/Dockerfile's comment; this is the aarch64 counterpart
# (a separate base image, not an add-on package, since musl cross toolchains
# are built per-arch, not shared like glibc's cross-gcc packages are).

FROM messense/rust-musl-cross:aarch64-musl@sha256:02e790506c5f15a533bc05b3af8719b16a8a2314480f6f0fdc0166432035d9b4

WORKDIR /src

# Pick up the base image's OS security fixes (security review S-10). The
# FROM digest pin means this re-runs whenever Renovate moves that digest.
RUN apt-get update -qq \
    && DEBIAN_FRONTEND=noninteractive apt-get -y upgrade \
    && rm -rf /var/lib/apt/lists/*

# The base image's stable lags rustc releases by months, and paws uses
# std APIs newer than it carries (Option::map_or_default, stable 1.97).
# Reinstall current stable so musl builds match the rust:1 builders; an
# in-place `rustup update` fails because the image strips component docs.
RUN rustup toolchain uninstall stable \
    && rustup toolchain install stable --no-self-update --profile minimal \
       --component rustfmt,clippy --target aarch64-unknown-linux-musl \
    && rustup default stable

# Release-metadata ARGs/LABEL come last, deliberately — see
# builders/linux-gnu/Dockerfile's comment on why (BuildKit cache
# invalidation cascades downstream from whichever layer's inputs changed;
# BUILDER_CREATED changes every release). No expensive install layer exists
# in this Dockerfile today, but keeping the convention consistent means
# adding one later doesn't silently reintroduce the bug.
ARG BUILDER_VERSION=0.0.0
ARG BUILDER_REVISION=unknown
ARG BUILDER_CREATED=unknown

LABEL org.opencontainers.image.title="paws-builder-linux-musl-aarch64" \
      org.opencontainers.image.description="Rust cross-compilation builder for aarch64-unknown-linux-musl" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="aarch64-unknown-linux-musl"
