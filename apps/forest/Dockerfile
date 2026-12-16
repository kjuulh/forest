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
    --mount=type=cache,id=forest-rust-release-v2,target=/compiler-cache,sharing=locked \
    sh /usr/local/lib/forest-ci-sccache.sh cargo chef cook --release \
    --bin forest-server --bin forest-event-migration --recipe-path recipe.json

COPY . .

RUN --mount=type=ssh \
    --mount=type=cache,id=forest-rust-release-v2,target=/compiler-cache,sharing=locked \
    sh /usr/local/lib/forest-ci-sccache.sh cargo build --release --bin forest-server --bin forest-event-migration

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
