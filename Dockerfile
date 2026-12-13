# syntax=docker/dockerfile:1.7
# OpenProxy (Rust backend + Astro dashboard) production image.
#
# Version: the product version's single source of truth is the root
# Cargo.toml [workspace.package].version. Pass it as
# --build-arg OPENPROXY_VERSION=<version> (CI/release do) to stamp
# the OCI version label; the build fails if the arg disagrees with
# Cargo.toml, and if web/package.json disagrees with Cargo.toml.
#
# Adapted from the 9Router oracle image (js/9router/Dockerfile: multi-
# stage build, non-root runner, DATA_DIR=/app/data, health endpoint),
# with the Node/Next standalone runtime replaced by the Rust server
# binary serving the static web/dist. Default port is 4623 (this
# product's default, crates/server/src/main.rs), not the oracle's
# 20128. See docs/build-and-release.md.

# ---------- web dashboard (static Astro build -> web/dist) ----------
FROM node:24-bookworm-slim AS web
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
WORKDIR /app/web
RUN corepack enable
COPY web/package.json web/pnpm-lock.yaml web/.npmrc ./
RUN --mount=type=cache,target=/root/.local/share/pnpm/store \
    pnpm install --frozen-lockfile
# Fail the image build on web/workspace version drift (the same
# parity .github/scripts/check-version.mjs enforces in CI).
COPY Cargo.toml /tmp/Cargo.toml
RUN web_version="$(sed -n 's/.*"version": *"\([^"]*\)".*/\1/p' package.json | head -n 1)" \
 && ws_version="$(sed -n '/^\[workspace\.package\]/,/^\[/p' /tmp/Cargo.toml | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -n 1)" \
 && if [ "$web_version" != "$ws_version" ]; then \
      echo "version drift: web/package.json=$web_version Cargo.toml=$ws_version" >&2; exit 1; \
    fi \
 && echo "version parity OK: $ws_version"
COPY web/ ./
RUN pnpm build

# ---------- Rust server (BoringSSL via btls-sys: cmake+perl+C/C++) --
FROM rust:1-bookworm AS rust
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
WORKDIR /app
# apt versions intentionally unpinned: bookworm point releases
# supersede pinned versions and break the build; the base image
# tag is the pin. (hadolint DL3008)
# hadolint ignore=DL3008
RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential clang cmake perl nasm pkg-config \
    && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
ARG OPENPROXY_VERSION=""
RUN ws_version="$(sed -n '/^\[workspace\.package\]/,/^\[/p' Cargo.toml | sed -n 's/^version *= *"\([^"]*\)".*/\1/p' | head -n 1)" \
 && if [ -n "$OPENPROXY_VERSION" ] && [ "$OPENPROXY_VERSION" != "$ws_version" ]; then \
      echo "OPENPROXY_VERSION=$OPENPROXY_VERSION != Cargo.toml version $ws_version" >&2; exit 1; \
    fi \
 && echo "building openproxy-server $ws_version"
COPY crates/ ./crates/
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/app/target \
    cargo build --release --locked -p openproxy-server \
    && cp target/release/openproxy-server /usr/local/bin/openproxy-server

# ---------- runtime --------------------------------------------------
FROM debian:bookworm-slim AS runner
WORKDIR /app

ARG OPENPROXY_VERSION=""
LABEL org.opencontainers.image.title="openproxy" \
      org.opencontainers.image.description="OpenProxy Rust backend + dashboard" \
      org.opencontainers.image.version="${OPENPROXY_VERSION}"

# ca-certificates: outbound TLS to providers. curl: HEALTHCHECK.
# libstdc++6: BoringSSL is C++ (statically linked, but its runtime
# may still be referenced dynamically).
# hadolint ignore=DL3008
RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates curl libstdc++6 \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home-dir /app openproxy \
    && mkdir -p /app/data \
    && chown -R openproxy:openproxy /app

COPY --from=rust /usr/local/bin/openproxy-server /usr/local/bin/openproxy-server
COPY --from=web /app/web/dist ./web/dist

# HOST/PORT/DATA_DIR are read by crates/server/src/main.rs; CLI flags
# (--host/--port/--data-dir/--web-dist) override them.
ENV HOST=0.0.0.0 \
    PORT=4623 \
    DATA_DIR=/app/data \
    NODE_ENV=production

EXPOSE 4623
VOLUME ["/app/data"]
USER openproxy
# Server shuts down gracefully on SIGTERM (crates/server/src/main.rs).
STOPSIGNAL SIGTERM

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
  CMD curl -fsS "http://127.0.0.1:${PORT}/api/health" || exit 1

ENTRYPOINT ["/usr/local/bin/openproxy-server", "--web-dist", "/app/web/dist"]
