# syntax=docker/dockerfile:1
FROM nvidia/cuda:12.4.1-devel-ubuntu22.04 AS builder

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev cmake g++ clang libclang-dev curl ca-certificates && \
    rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal

WORKDIR /app
COPY Cargo.toml Cargo.lock* VERSION ./
COPY src ./src
COPY docs ./docs
COPY site ./site

ARG GRALHA_FEATURES="whisper-cuda,onnx"
ARG CMAKE_CUDA_ARCHITECTURES="61;75;86"
ENV CMAKE_CUDA_ARCHITECTURES=${CMAKE_CUDA_ARCHITECTURES}

RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/root/.cache/ort.pyke.io \
    --mount=type=cache,target=/app/target \
    set -eu; \
    cargo build --release --features "${GRALHA_FEATURES}"; \
    cp /app/target/release/gralha /tmp/gralha-bin; \
    mkdir -p /tmp/ort-libs; \
    find /app/target/release -maxdepth 3 -name 'libonnxruntime*.so*' -exec cp -a {} /tmp/ort-libs/ \;

FROM nvidia/cuda:12.4.1-runtime-ubuntu22.04

ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates ffmpeg curl wget libgomp1 && \
    rm -rf /var/lib/apt/lists/* && \
    useradd -u 1000 -m appuser && \
    mkdir -p /app/data /app/models /app/logs && \
    chown -R 1000:1000 /app

WORKDIR /app
COPY --from=builder /tmp/gralha-bin /usr/local/bin/gralha
COPY --from=builder /tmp/ort-libs/ /usr/local/lib/
RUN ldconfig

USER 1000:1000
EXPOSE 7860

ENTRYPOINT ["/usr/local/bin/gralha", "--base-dir", "/app", "serve"]
