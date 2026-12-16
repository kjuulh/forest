FROM rust:1.100-trixie AS chef

WORKDIR /app

ENV CARGO_NET_GIT_FETCH_WITH_CLI=true

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    pkg-config \
    ca-certificates \
    curl \
    git ssh \
    && rm -rf /var/lib/apt/lists/*

RUN git config --global url."ssh://git@github.com".insteadOf https://github.com && \
    mkdir -p -m 0600 ~/.ssh && ssh-keyscan github.com >> ~/.ssh/known_hosts

ENV SQLX_OFFLINE=true

RUN cargo install cargo-chef --locked --version 0.1.78

FROM chef AS planner

COPY . .

RUN --mount=type=ssh cargo chef prepare --recipe-path recipe.json

FROM scratch AS forest-sccache-archive
FROM scratch AS forest-workspace-sccache-archive
FROM rust:1.100-trixie AS sccache-import
# Re-run the transfer without --no-cache, which can discard the shared mount.
ARG SCCACHE_TRANSFER_NONCE
ARG SCCACHE_PRIME=0
ARG SCCACHE_WORKSPACE_PRIME=0
RUN --mount=type=bind,from=forest-sccache-archive,target=/seed \
    --mount=type=bind,from=forest-workspace-sccache-archive,target=/workspace-seed \
    --mount=type=cache,id=forest-rust-release-v1,target=/compiler-cache,sharing=locked \
    set -e; \
    workspace=/compiler-cache/workspace; \
    rm -rf "$workspace"; \
    mkdir -p "$workspace/objects"; \
    if [ -f /workspace-seed/sccache.tar ]; then \
      if tar -xf /workspace-seed/sccache.tar -C "$workspace/objects"; then \
        touch "$workspace/.enabled"; \
      else \
        rm -rf "$workspace/objects"; \
        mkdir "$workspace/objects"; \
      fi; \
    fi; \
    if [ "$SCCACHE_WORKSPACE_PRIME" = 1 ]; then \
      touch "$workspace/.enabled" "$workspace/.prime"; \
    fi; \
    rm -f /compiler-cache/.enabled /compiler-cache/.prime /compiler-cache/.compiled && \
    mkdir -p /compiler-cache/objects && \
    if [ -f /seed/sccache.tar ]; then \
      if ! tar -xf /seed/sccache.tar -C /compiler-cache/objects; then \
        rm -rf /compiler-cache/objects && mkdir /compiler-cache/objects || exit 1; \
        if [ "$SCCACHE_PRIME" != 1 ]; then exit 1; fi; \
        echo "Compiler archive unreadable; priming from an empty cache"; \
      fi; \
    elif [ "$SCCACHE_PRIME" != 1 ]; then \
      exit 0; \
    fi && \
    if [ "$SCCACHE_PRIME" = 1 ]; then \
      touch /compiler-cache/.prime; \
    fi && \
    touch /compiler-cache/.enabled

FROM rust:1.100-trixie AS sccache-snapshot
ARG SCCACHE_TRANSFER_NONCE
RUN --mount=type=cache,id=forest-rust-release-v1,target=/compiler-cache,sharing=locked \
    mkdir /snapshot && \
    if [ -f /compiler-cache/.compiled ]; then \
      tar -cf /snapshot/sccache.tar -C /compiler-cache/objects . || exit; \
    fi && \
    if [ -f /compiler-cache/workspace/.compiled ]; then \
      tar -cf /snapshot/workspace.tar -C /compiler-cache/workspace/objects .; \
    fi

FROM scratch AS sccache-export
COPY --from=sccache-snapshot /snapshot/ /

FROM chef AS builder

ARG FOREST_SCCACHE=0
ARG TARGETARCH
RUN --mount=type=bind,source=ci-install-sccache.sh,target=/tmp/ci-install-sccache.sh \
    if [ "$FOREST_SCCACHE" = 1 ] && [ "$TARGETARCH" = amd64 ] && \
      ! sh /tmp/ci-install-sccache.sh /usr/local/bin; then \
      rm -f /usr/local/bin/sccache; \
      echo "sccache unavailable; continuing without compiler caching"; \
    fi

COPY ci-sccache.sh /usr/local/lib/forest-ci-sccache.sh
COPY --from=planner /app/recipe.json recipe.json

RUN --mount=type=ssh \
    --mount=type=cache,id=forest-rust-release-v1,target=/compiler-cache,sharing=locked \
    sh /usr/local/lib/forest-ci-sccache.sh cook cargo chef cook --release \
    --bin forest-server --bin forest-event-migration --recipe-path recipe.json

COPY . .

# Keep workspace objects out of the dependency LRU, including on cold cooks.
RUN --mount=type=ssh \
    --mount=type=cache,id=forest-rust-release-v1,target=/compiler-cache,sharing=locked \
    if [ -f /compiler-cache/workspace/.enabled ]; then \
      export SCCACHE_DIR=/compiler-cache/workspace/objects; \
      export SCCACHE_LOCAL_RW_MODE=READ_ONLY; \
      if [ -f /compiler-cache/workspace/.prime ]; then export SCCACHE_LOCAL_RW_MODE=READ_WRITE; fi; \
      exec sh ./ci-workspace-sccache.sh cargo build --release --bin forest-server --bin forest-event-migration; \
    fi; \
    exec sh /usr/local/lib/forest-ci-sccache.sh build cargo build --release --bin forest-server --bin forest-event-migration

# Forest's own Terraform provider, so a forest/terraform@1 destination can
# manage an organisation. Its source is the `terraform-provider-src` build
# context (apps/terraform-provider-forest): CI passes it, and a local build
# adds `--build-context terraform-provider-src=../terraform-provider-forest`.
FROM golang:1.26-trixie AS terraform-provider

ARG TERRAFORM_PROVIDER_VERSION=0.1.0
ARG TARGETOS=linux
ARG TARGETARCH=amd64

WORKDIR /src
COPY --from=terraform-provider-src . .
RUN mirror="/out/registry.terraform.io/understory-io/forest/${TERRAFORM_PROVIDER_VERSION}/${TARGETOS}_${TARGETARCH}" \
    && mkdir -p "$mirror" \
    && CGO_ENABLED=0 GOOS="$TARGETOS" GOARCH="$TARGETARCH" go build -trimpath -buildvcs=false \
        -ldflags "-s -w -X main.version=${TERRAFORM_PROVIDER_VERSION}" \
        -o "$mirror/terraform-provider-forest_v${TERRAFORM_PROVIDER_VERSION}" .

# Fargate's embedded runner has no external catalog mount. Publish only the
# checked executables and index; the archive/keyring stay in this build stage.
FROM debian:13-slim AS opentofu-catalog
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl gpgv unzip \
    && rm -rf /var/lib/apt/lists/*
COPY build-opentofu-catalog opentofu-linux-amd64.txt /build/
RUN bash /build/build-opentofu-catalog /build/opentofu-linux-amd64.txt /catalog

FROM debian:13-slim AS production

ENV TERRAFORM_EXE=tofu

ARG TOFU_VERSION=1.12.6

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates curl apt-transport-https gnupg git jq \
    && rm -rf /var/lib/apt/lists/* \
    && install -m 0755 -d /etc/apt/keyrings \
    && curl -fsSL https://get.opentofu.org/opentofu.gpg | tee /etc/apt/keyrings/opentofu.gpg >/dev/null \
    && curl -fsSL https://packages.opentofu.org/opentofu/tofu/gpgkey | gpg --no-tty --batch --dearmor -o /etc/apt/keyrings/opentofu-repo.gpg >/dev/null \
    && chmod a+r /etc/apt/keyrings/opentofu.gpg /etc/apt/keyrings/opentofu-repo.gpg \
    && echo \
  "deb [signed-by=/etc/apt/keyrings/opentofu.gpg,/etc/apt/keyrings/opentofu-repo.gpg] https://packages.opentofu.org/opentofu/tofu/any/ any main \n\
deb-src [signed-by=/etc/apt/keyrings/opentofu.gpg,/etc/apt/keyrings/opentofu-repo.gpg] https://packages.opentofu.org/opentofu/tofu/any/ any main" | \
  tee /etc/apt/sources.list.d/opentofu.list > /dev/null \
    && chmod a+r /etc/apt/sources.list.d/opentofu.list \
    && apt-get update \
    && apt-get install -y "tofu=${TOFU_VERSION}" \
    && tofu version | grep -q "v${TOFU_VERSION}"

WORKDIR /app

COPY --from=builder /app/target/release/forest-server /usr/local/bin/forest-server
COPY --chmod=0555 install-native-reader /usr/local/bin/install-native-reader
COPY --from=builder /app/target/release/forest-event-migration /usr/local/bin/forest-event-migration
COPY --from=terraform-provider /out /usr/local/share/forest/terraform-providers
COPY --from=opentofu-catalog /catalog /usr/local/share/forest/opentofu/linux_amd64
ENV FOREST_TERRAFORM_BUNDLED_PROVIDERS=/usr/local/share/forest/terraform-providers

RUN groupadd -r appuser && useradd -r -g appuser appuser \
    && chown -R appuser:appuser /app \
    && chown appuser:appuser /usr/bin/tofu
USER appuser

ARG GIT_SHA=""
ARG BUILD_TIME=""
ENV FOREST_GIT_SHA=$GIT_SHA
ENV FOREST_BUILD_TIME=$BUILD_TIME

ENTRYPOINT ["forest-server"]
