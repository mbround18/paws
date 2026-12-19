# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for x86_64-unknown-linux-musl. Built from the official rust image
# plus Debian's own musl packages, so no third party sits between upstream
# and paws's musl release binaries (security review S-10): `musl-tools`
# provides `musl-gcc`, a wrapper that drives the system gcc against musl's
# headers and libraries via a specs file. Built through Dagger, not
# `docker build` directly — see builders/README.md.
#
# C only: Debian has no libstdc++ built against musl, so crates that compile
# C++ (`cc::Build::cpp(true)`, cxx, rocksdb, ...) don't build for this target.

FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85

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
        clang \
        cmake \
        musl-tools \
        zip

# The triple-prefixed names the previous (messense/rust-musl-cross) base put
# on PATH, kept so build scripts and configs that name them still work.
RUN for tool in ar nm objcopy objdump ranlib readelf strip; do \
        ln -s "/usr/bin/$tool" "/usr/local/bin/x86_64-unknown-linux-musl-$tool"; \
    done && \
    ln -s /usr/bin/musl-gcc /usr/local/bin/x86_64-unknown-linux-musl-gcc && \
    ln -s /usr/bin/musl-gcc /usr/local/bin/x86_64-unknown-linux-musl-cc

RUN rustup target add x86_64-unknown-linux-musl && \
    rustup component add rustfmt clippy

# CARGO_BUILD_TARGET, RUST_MUSL_CROSS_TARGET and TARGET_* match what the
# previous base set; CC_/AR_ are the per-target names cc-rs reads first.
#
# The linker is the plain gcc driver, not the musl wrapper: rustc links musl
# targets self-contained (its own crt objects and musl libc.a), and musl's
# specs file replaces gcc's link spec, dropping `-static-pie` handling — the
# wrapper as linker produces a PIE with a /lib/ld-musl interpreter instead of
# a static binary (verified when this image was built).
ENV CARGO_BUILD_TARGET=x86_64-unknown-linux-musl \
    RUST_MUSL_CROSS_TARGET=x86_64-unknown-linux-musl \
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=gcc \
    CC_x86_64_unknown_linux_musl=x86_64-unknown-linux-musl-gcc \
    AR_x86_64_unknown_linux_musl=x86_64-unknown-linux-musl-ar \
    TARGET_CC=x86_64-unknown-linux-musl-gcc \
    TARGET_AR=x86_64-unknown-linux-musl-ar \
    TARGET_RANLIB=x86_64-unknown-linux-musl-ranlib

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately — see
# builders/linux-gnu/Dockerfile's comment on why (BuildKit cache
# invalidation cascades downstream from whichever layer's inputs changed;
# BUILDER_CREATED changes every release).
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
