# syntax=docker/dockerfile:1.29
#
# Builder for `paws helm` (lint/package Helm charts). No maintained
# "official" Helm runtime image exists to just pull (unlike `rust:1-bookworm`
# or `astral/uv:*` for the rust/python toolchains) — `alpine/helm` on Docker
# Hub is a third party's own versioning scheme, not Helm's — so this installs
# Helm's real upstream release tarball from get.helm.sh, pinned to a specific
# released version via HELM_VERSION and checked against the `.sha256sum`
# published beside it. Not the get-helm-3 script: fetching that from helm's
# `main` branch ran whatever was on main at build time (security review S-10). Built through Dagger, not `docker build`
# directly — see builders/README.md.

FROM alpine:3.25@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc

# Bumped by renovate.json's helm customManager, together with compose.yml's default.
ARG HELM_VERSION=v3.22.2
ARG TARGETARCH

RUN apk upgrade --no-cache && \
    apk add --no-cache bash curl ca-certificates git openssl && \
    tarball="helm-${HELM_VERSION}-linux-${TARGETARCH:-amd64}.tar.gz" && \
    cd /tmp && \
    curl -fsSLO "https://get.helm.sh/${tarball}" && \
    curl -fsSLO "https://get.helm.sh/${tarball}.sha256sum" && \
    sha256sum -c "${tarball}.sha256sum" && \
    tar -xzf "${tarball}" --strip-components=1 -C /usr/local/bin "linux-${TARGETARCH:-amd64}/helm" && \
    rm -f "${tarball}" "${tarball}.sha256sum" && \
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
