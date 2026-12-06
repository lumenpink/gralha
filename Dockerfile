FROM rust:slim-bookworm AS builder

RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev cmake g++ curl ca-certificates && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY Cargo.toml Cargo.lock* VERSION ./
COPY src ./src
COPY docs ./docs
COPY site ./site

RUN cargo build --release

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates ffmpeg curl wget && \
    rm -rf /var/lib/apt/lists/* && \
    useradd -u 1000 -m appuser && \
    mkdir -p /data /models /logs && \
    chown -R 1000:1000 /data /models /logs

WORKDIR /app
COPY --from=builder /app/target/release/gralha /usr/local/bin/gralha

USER 1000:1000
EXPOSE 7860

ENTRYPOINT ["/usr/local/bin/gralha", "--base-dir", "/app", "serve"]
