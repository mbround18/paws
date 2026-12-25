# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for `paws ci --toolchain esp32`: Rust + the ESP-IDF/`embuild` Rust
# toolchain (Xtensa-patched `rustc` + the `riscv32im*-esp-espidf` targets),
# installed via `espup` (the official ESP Rust toolchain installer — "shell
# to the real installer, don't reimplement it", same precedent
# `builders/tauri-android`'s Android SDK/NDK install and
# `crates/paws-provision`'s `install_rust`/`install_go` already follow) —
# not a from-scratch Xtensa LLVM/rustc build. Also installs `libclang`/
# `clang` (esp-idf-sys's `bindgen` step needs it — `LIBCLANG_PATH` is set
# here as a Dockerfile ENV, rather than the runtime auto-detection a local,
# non-containerized dev setup needs, since a container can just install the
# library at a known, fixed path), `python3`+pip+venv (ESP-IDF's own
# `embuild`-driven CMake/component build creates a Python virtualenv),
# `ldproxy` (the linker every `*-espidf` target is configured with), and
# `espflash` (`cargo install espflash` — used here for *packaging*
# artifacts, e.g. `espflash save-image`, not `espflash flash`, which needs a
# real USB-attached board no CI runner has).
#
# Joins the `tauri-android`/`flatpak`/`java` "needs multiple toolchains
# combined, no single public image provides it" category from
# docs/ROADMAP.md's builder-image policy — plain `rust:1-bookworm` has none
# of espup's Xtensa toolchain, libclang, or Python.

FROM rust:1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d

ARG ESPUP_VERSION=0.19.0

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
        libclang-dev clang python3 python3-pip python3-venv curl ca-certificates git

ENV LIBCLANG_PATH=/usr/lib/llvm-14/lib

RUN cargo install espup --version "${ESPUP_VERSION}" --locked && \
    espup install && \
    cargo install espflash ldproxy --locked && \
    # Only the installed binaries are needed: the crate sources left behind are
    # ~400 MB, and their old lockfiles show up as CVEs in image scans.
    rm -rf "${CARGO_HOME}/registry"

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately — see
# builders/tauri-android/Dockerfile's header comment on why: BUILDER_CREATED
# changes on every release, and BuildKit invalidates every layer *after* the
# one whose inputs changed, so putting this before the espup/toolchain
# install layers above (by far the slowest step here, given the Xtensa
# toolchain + ESP-IDF download size) would re-download the whole thing on
# every single release even though nothing about it actually changed.
ARG BUILDER_VERSION=0.0.0
ARG BUILDER_REVISION=unknown
ARG BUILDER_CREATED=unknown

LABEL org.opencontainers.image.title="paws-builder-esp32" \
      org.opencontainers.image.description="Rust + espup ESP toolchain + libclang + espflash builder for paws ci --toolchain esp32" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="esp32"
