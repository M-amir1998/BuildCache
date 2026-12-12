# syntax=docker/dockerfile:1
#
# BuildCache server image: multi-stage build, non-root user, data on a volume.
#
#   docker build -t buildcache:local .
#   docker compose up -d      # networked, token auth, published on 127.0.0.1 only
#
# Status: supplied, not built. No Docker daemon was available when it was
# written, so this is also the project's first Linux build; see
# PROJECT_STATUS.md and docs/ci.md.
#
# The default configuration listens on 127.0.0.1 inside the container, so a
# plain `docker run` exposes nothing. compose.yaml switches to
# server.network.toml, which listens on all container interfaces and requires
# token authentication; the server refuses a non-loopback address without it.
# The image contains no secrets: tokens are mounted at run time.

ARG RUST_VERSION=1.95.0
ARG DEBIAN_RELEASE=bookworm

FROM rust:${RUST_VERSION}-slim-${DEBIAN_RELEASE} AS build
ARG RUST_VERSION
# rust-toolchain.toml tracks "stable"; use the image's pinned toolchain
# instead of letting rustup download another one.
ENV RUSTUP_TOOLCHAIN=${RUST_VERSION} \
    CARGO_BUILD_JOBS=2 \
    CARGO_INCREMENTAL=0 \
    CARGO_TERM_COLOR=never
WORKDIR /src
COPY . .
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    cargo build --release --locked -p cache-cli \
 && install -m 0755 target/release/buildcache /usr/local/bin/buildcache

FROM debian:${DEBIAN_RELEASE}-slim
RUN groupadd --system --gid 10001 buildcache \
 && useradd --system --uid 10001 --gid 10001 --no-create-home \
      --home-dir /var/lib/buildcache --shell /usr/sbin/nologin buildcache \
 && mkdir -p /var/lib/buildcache /etc/buildcache \
 && chown 10001:10001 /var/lib/buildcache \
 && chmod 0750 /var/lib/buildcache
COPY --from=build /usr/local/bin/buildcache /usr/local/bin/buildcache
COPY deploy/docker/server.toml deploy/docker/server.network.toml /etc/buildcache/
USER 10001:10001
VOLUME ["/var/lib/buildcache"]
EXPOSE 8080
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD ["buildcache", "--server", "http://127.0.0.1:8080", "doctor"]
ENTRYPOINT ["buildcache"]
CMD ["serve", "--config", "/etc/buildcache/server.toml"]
