# syntax=docker/dockerfile:1.7

ARG RUST_VERSION=1.100
ARG XX_VERSION=1.6.1

FROM --platform=$BUILDPLATFORM tonistiigi/xx:${XX_VERSION} AS xx

FROM --platform=$BUILDPLATFORM rust:${RUST_VERSION}-alpine AS build
COPY --from=xx / /
RUN apk add --no-cache clang lld musl-dev file
ARG TARGETPLATFORM
# SQLite, zstd et ring compilent du C pour la cible.
RUN xx-apk add --no-cache musl-dev gcc
WORKDIR /src
COPY Cargo.toml Cargo.lock rustfmt.toml ./
COPY crates ./crates
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target,id=savesync-target-${TARGETPLATFORM} \
    xx-cargo build --release --locked -p savesync-server \
 && xx-verify --static "target/$(xx-cargo --print-target-triple)/release/savesync-server" \
 && cp "target/$(xx-cargo --print-target-triple)/release/savesync-server" /savesync-server \
 && mkdir -p /rootfs/data /rootfs/db

FROM scratch
LABEL org.opencontainers.image.title="SaveSync-Server" \
      org.opencontainers.image.description="Serveur auto-hébergé SaveSync : sauvegarde, versions et restauration des saves de jeux." \
      org.opencontainers.image.source="https://github.com/Corrosive35/SaveSync-Server"
COPY --from=build /savesync-server /usr/local/bin/savesync-server
# Pas d'instruction VOLUME : un volume anonyme passerait le contrôle « /data est monté » et serait perdu.
COPY --from=build --chown=99:100 /rootfs/ /
ENV SAVESYNC_DATA_DIR=/data \
    SAVESYNC_PORT=7420 \
    SAVESYNC_LOG=info
USER 99:100
EXPOSE 7420/tcp 5353/udp
HEALTHCHECK --interval=60s --timeout=10s --start-period=30s --retries=3 \
    CMD ["/usr/local/bin/savesync-server", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/savesync-server"]
