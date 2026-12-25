# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for aarch64-unknown-linux-musl, cross-compiled from an x86_64 host.
# Built from the official rust image plus Debian's own packages, so no third
# party sits between upstream and paws's musl release binaries (security
# review S-10). Debian ships no aarch64 musl cross-gcc, but it does ship the
# two halves: the aarch64 cross-gcc (`gcc-aarch64-linux-gnu`) and musl's
# arm64 headers, libraries and gcc specs file (`musl-dev:arm64`, multiarch).
# The wrapper below joins them the same way Debian's own `musl-gcc` does for
# the native arch. Built through Dagger, not `docker build` directly — see
# builders/README.md.
#
# C only: Debian has no libstdc++ built against musl, so crates that compile
# C++ (`cc::Build::cpp(true)`, cxx, rocksdb, ...) don't build for this target.

FROM rust:1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d

# `docker-clean` (in every Debian/Ubuntu base image) deletes the .deb archives
# after each apt run, which would leave the cache mount below permanently
# empty -- see builders/README.md for the measurement.
RUN --mount=type=cache,target=/var/cache/apt,sharing=locked \
    --mount=type=cache,target=/var/lib/apt,sharing=locked \
    rm -f /etc/apt/apt.conf.d/docker-clean && \
    echo 'Binary::apt::APT::Keep-Downloaded-Packages "true";' \
        > /etc/apt/apt.conf.d/keep-cache && \
    dpkg --add-architecture arm64 && \
    apt-get update -qq && \
    DEBIAN_FRONTEND=noninteractive apt-get -y upgrade && \
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        clang \
        cmake \
        gcc-aarch64-linux-gnu \
        musl-dev:arm64 \
        zip

# The cross-gcc driven against musl, plus the triple-prefixed names the
# previous (messense/rust-musl-cross) base put on PATH, kept so build scripts
# and configs that name them still work. binutils are libc-agnostic, so the
# glibc cross ones serve musl as-is.
RUN printf '%s\n' '#!/bin/sh' \
        'exec aarch64-linux-gnu-gcc "$@" -specs /usr/lib/aarch64-linux-musl/musl-gcc.specs' \
        > /usr/local/bin/aarch64-unknown-linux-musl-gcc && \
    chmod 0755 /usr/local/bin/aarch64-unknown-linux-musl-gcc && \
    ln -s aarch64-unknown-linux-musl-gcc /usr/local/bin/aarch64-unknown-linux-musl-cc && \
    for tool in ar nm objcopy objdump ranlib readelf strip; do \
        ln -s "/usr/bin/aarch64-linux-gnu-$tool" "/usr/local/bin/aarch64-unknown-linux-musl-$tool"; \
    done

RUN rustup target add aarch64-unknown-linux-musl && \
    rustup component add rustfmt clippy

# CARGO_BUILD_TARGET, RUST_MUSL_CROSS_TARGET and TARGET_* match what the
# previous base set; CC_/AR_ are the per-target names cc-rs reads first.
#
# The linker is the plain gcc driver, not the musl wrapper: rustc links musl
# targets self-contained (its own crt objects and musl libc.a), and musl's
# specs file replaces gcc's link spec, dropping `-static-pie` handling — the
# wrapper as linker produces a PIE with a /lib/ld-musl interpreter instead of
# a static binary (verified when this image was built).
ENV CARGO_BUILD_TARGET=aarch64-unknown-linux-musl \
    RUST_MUSL_CROSS_TARGET=aarch64-unknown-linux-musl \
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-gnu-gcc \
    CC_aarch64_unknown_linux_musl=aarch64-unknown-linux-musl-gcc \
    AR_aarch64_unknown_linux_musl=aarch64-unknown-linux-musl-ar \
    TARGET_CC=aarch64-unknown-linux-musl-gcc \
    TARGET_AR=aarch64-unknown-linux-musl-ar \
    TARGET_RANLIB=aarch64-unknown-linux-musl-ranlib

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately — see
# builders/linux-gnu/Dockerfile's comment on why (BuildKit cache
# invalidation cascades downstream from whichever layer's inputs changed;
# BUILDER_CREATED changes every release).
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
