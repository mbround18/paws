# syntax=docker/dockerfile:1.29
#
# Builder for x86_64-unknown-linux-musl. Based on messense/rust-musl-cross —
# a maintained, known-good musl cross toolchain (the same family of images
# cross-rs/cross itself uses for musl targets) rather than hand-rolling a
# musl cross-gcc from scratch. Built through Dagger, not `docker build`
# directly — see builders/README.md.

FROM messense/rust-musl-cross:x86_64-musl@sha256:3f1010eb48311dfde5d51f011163451940af34bd317355c4a8652ce6b4b61051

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
       --component rustfmt,clippy --target x86_64-unknown-linux-musl \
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

LABEL org.opencontainers.image.title="paws-builder-linux-musl-x86_64" \
      org.opencontainers.image.description="Rust cross-compilation builder for x86_64-unknown-linux-musl" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="x86_64-unknown-linux-musl"
