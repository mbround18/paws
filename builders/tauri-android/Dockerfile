# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for Tauri apps on Android. JDK 17 + Android SDK (platform-tools,
# a platform, build-tools, the NDK) + Rust's Android cross targets + Node
# (for the frontend build) — see
# https://tauri.app/start/prerequisites/#android, which is explicit that
# only ANDROID_HOME and NDK_HOME need to be set (no specific SDK/NDK
# version pinned upstream); the versions below are just this image's
# current pin, bumpable via the ARGs.
#
# Assumes the target repo has already run `tauri android init` (i.e.
# `src-tauri/gen/android` is committed) — paws builds what's already in the
# repo, it doesn't scaffold mobile projects itself.
#
# Unlike `builders/macos` (osxcross lets Rust cross-compile against the
# Darwin ABI using Apple's redistributed SDK headers), there is no
# equivalent for iOS: Tauri's iOS build shells out to Xcode's own
# `xcodebuild`, which only runs on genuine macOS under Apple's license
# terms. Android has no such constraint — the SDK/NDK are plain
# redistributable downloads and the whole toolchain runs on Linux, which is
# what makes this image possible at all.

FROM rust:1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d

ARG NODE_MAJOR=24
ARG ANDROID_CMDLINE_TOOLS_VERSION=17093898
ARG ANDROID_CMDLINE_TOOLS_SHA1=004febf4fc1c08a429c3a8bb9811ce5b48c69652
ARG ANDROID_PLATFORM=android-34
ARG ANDROID_BUILD_TOOLS_VERSION=34.0.0
ARG ANDROID_NDK_VERSION=27.0.12077973

ENV ANDROID_HOME=/opt/android-sdk
ENV ANDROID_SDK_ROOT=${ANDROID_HOME}
ENV NDK_HOME=${ANDROID_HOME}/ndk/${ANDROID_NDK_VERSION}
ENV PATH="${ANDROID_HOME}/cmdline-tools/latest/bin:${ANDROID_HOME}/platform-tools:${PATH}"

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
        curl ca-certificates unzip openjdk-17-jdk-headless && \
    ln -sf "/usr/lib/jvm/java-17-openjdk-$(dpkg --print-architecture)" /usr/lib/jvm/default-java && \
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
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends nodejs

ENV JAVA_HOME=/usr/lib/jvm/default-java

RUN mkdir -p "${ANDROID_HOME}/cmdline-tools" && \
    curl -fsSL -o /tmp/cmdline-tools.zip \
        "https://dl.google.com/android/repository/commandlinetools-linux-${ANDROID_CMDLINE_TOOLS_VERSION}_latest.zip" && \
    echo "${ANDROID_CMDLINE_TOOLS_SHA1}  /tmp/cmdline-tools.zip" | sha1sum -c - && \
    unzip -q /tmp/cmdline-tools.zip -d "${ANDROID_HOME}/cmdline-tools" && \
    mv "${ANDROID_HOME}/cmdline-tools/cmdline-tools" "${ANDROID_HOME}/cmdline-tools/latest" && \
    rm /tmp/cmdline-tools.zip && \
    yes | sdkmanager --licenses --sdk_root="${ANDROID_HOME}" >/dev/null && \
    sdkmanager --sdk_root="${ANDROID_HOME}" \
        "platform-tools" \
        "platforms;${ANDROID_PLATFORM}" \
        "build-tools;${ANDROID_BUILD_TOOLS_VERSION}" \
        "ndk;${ANDROID_NDK_VERSION}" && \
    # cmdline-tools 23+ no longer records every license with `--licenses`, only
    # those of the packages it installs. Gradle reads these files before it
    # downloads a missing SDK package, so keep the set earlier images shipped.
    cd "${ANDROID_HOME}/licenses" && \
    printf '\n%s' 601085b94cd77f0b54ff86406957099ebe79c4d6 > android-googletv-license && \
    printf '\n%s' ceff83576aac4f7f37cb98fe189e9fb3c49d3b81 > android-googlexr-license && \
    printf '\n%s' 859f317696f67ef3d7f30a50a5560e7834b43903 > android-sdk-arm-dbt-license && \
    printf '\n%s' 84831b9409646a918e30573bab4c9c91346d8abd > android-sdk-preview-license && \
    printf '\n%s' 33b6a2b64607f11b759f320ef9dff4ae5c47d97a > google-gdk-license && \
    printf '\n%s' 3a7848b1d7366ca5cfa0be477627644ca73f47e3 > microxr-sysimage-license && \
    printf '\n%s' e9acab5b5fbb560a72cfaecce8946896ff6aab9d > mips-android-sysimage-license && \
    # The NDK bundles a setuptools with known CVEs for its own Python (used by
    # its debugger scripts, never by a build). That Python has no TLS, so it
    # can't upgrade the package; remove it.
    "${NDK_HOME}/toolchains/llvm/prebuilt/linux-x86_64/python3/bin/python3" \
        -m pip uninstall -y --root-user-action=ignore setuptools

RUN rustup target add \
    aarch64-linux-android \
    armv7-linux-androideabi \
    i686-linux-android \
    x86_64-linux-android

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately: BUILDER_CREATED
# changes on every single release, and BuildKit's cache invalidates every
# layer *after* the one whose inputs changed — put this LABEL before the
# apt-get/Android SDK/NDK/rustup layers above (by far the slowest steps
# here, given the SDK/NDK download sizes) and every release would fully
# re-download and reinstall the whole toolchain from scratch, even though
# nothing about it actually changed (verified directly against
# builders/linux-gnu, the same pattern this Dockerfile follows).
ARG BUILDER_VERSION=0.0.0
ARG BUILDER_REVISION=unknown
ARG BUILDER_CREATED=unknown

LABEL org.opencontainers.image.title="paws-builder-tauri-android" \
      org.opencontainers.image.description="JDK + Android SDK/NDK + Rust + Node builder for Tauri apps on Android" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="tauri-android"
