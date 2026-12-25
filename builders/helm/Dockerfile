# syntax=docker/dockerfile:1.29@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
#
# Builder for `paws helm` (lint/package Helm charts). No maintained
# "official" Helm runtime image exists to just pull (unlike `rust:1-bookworm`
# or `astral/uv:*` for the rust/python toolchains) — `alpine/helm` on Docker
# Hub is a third party's own versioning scheme, not Helm's — so this installs
# Helm's real upstream release tarball from get.helm.sh, pinned to a specific
# released version via HELM_VERSION and checked against a per-arch sha256
# pinned below (not a `.sha256sum` fetched from the same host, which a
# compromised get.helm.sh could swap along with the tarball). Not the get-helm-3 script: fetching that from helm's
# `main` branch ran whatever was on main at build time (security review S-10). Built through Dagger, not `docker build`
# directly — see builders/README.md.

FROM alpine:3.25@sha256:deacde40308b959536d03736c06b3d40e090189155a25fe244ec5c606cf9dc2e

# Bumped by renovate.json's helm customManager, together with compose.yml's default.
# The sha256 pins below must be updated alongside every HELM_VERSION bump --
# Renovate can't compute them, so a bump PR fails this build until they're
# replaced with the values listed in that version's GitHub release notes
# (`gh release view <version> -R helm/helm`), cross-checked against get.helm.sh.
ARG HELM_VERSION=v3.22.2
ARG HELM_SHA256_AMD64=ceb5ab7ba9f8e973a79c23fe68b5932dbf4f943cb2de0679aaf54e68794a9ffd
ARG HELM_SHA256_ARM64=1206981b10ab2ec836a94c9b9041712baf465d58bf89841d57366d4e04c80e7d
ARG TARGETARCH

RUN apk upgrade --no-cache && \
    apk add --no-cache bash curl ca-certificates git openssl && \
    arch="${TARGETARCH:-amd64}" && \
    case "$arch" in \
      amd64) sha256="$HELM_SHA256_AMD64" ;; \
      arm64) sha256="$HELM_SHA256_ARM64" ;; \
      *) echo "no pinned helm sha256 for arch $arch" >&2; exit 1 ;; \
    esac && \
    tarball="helm-${HELM_VERSION}-linux-${arch}.tar.gz" && \
    cd /tmp && \
    curl -fsSLO "https://get.helm.sh/${tarball}" && \
    echo "${sha256}  ${tarball}" | sha256sum -c - && \
    tar -xzf "${tarball}" --strip-components=1 -C /usr/local/bin "linux-${arch}/helm" && \
    rm -f "${tarball}" && \
    helm version

WORKDIR /src

# Release-metadata ARGs/LABEL come last, deliberately — see
# builders/linux-gnu/Dockerfile's comment on why (BuildKit cache
# invalidation cascades downstream from whichever layer's inputs changed;
# BUILDER_CREATED changes every release, and the Helm install above is the
# only slow step here).
ARG BUILDER_VERSION=0.0.0
ARG BUILDER_REVISION=unknown
ARG BUILDER_CREATED=unknown

LABEL org.opencontainers.image.title="paws-builder-helm" \
      org.opencontainers.image.description="Helm CLI builder for linting/packaging Helm charts" \
      org.opencontainers.image.source="https://github.com/mbround18/paws" \
      org.opencontainers.image.version="${BUILDER_VERSION}" \
      org.opencontainers.image.revision="${BUILDER_REVISION}" \
      org.opencontainers.image.created="${BUILDER_CREATED}" \
      io.paws.targets="helm"
