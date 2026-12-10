# syntax=docker/dockerfile:1
# Build directly inside server/:
#   cd server && docker build -t shellax-server .
FROM rust:1-bookworm AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends cmake \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml ./
COPY proto ./proto
COPY src ./src
RUN cargo build --release --bin shellax-server \
    && strip /src/target/release/shellax-server

FROM gcr.io/distroless/cc-debian12:nonroot
LABEL org.opencontainers.image.title="ShellAX Relay Server" \
      org.opencontainers.image.description="Self-hosted signaling and P2P relay server for ShellAX" \
      org.opencontainers.image.source="https://github.com/daxiangme/ShellAX" \
      org.opencontainers.image.licenses="AGPL-3.0-only"
USER 65532:65532
COPY --from=builder /src/target/release/shellax-server /usr/local/bin/shellax-server
EXPOSE 8443/tcp 3478/udp
ENV SHELLAX_TCP_LISTEN=0.0.0.0:8443 \
    SHELLAX_UDP_LISTEN=0.0.0.0:3478 \
    SHELLAX_DATA_DIR=/data
ENTRYPOINT ["/usr/local/bin/shellax-server"]
