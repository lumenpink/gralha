# syntax=docker/dockerfile:1
FROM debian:trixie-slim AS builder

ENV DEBIAN_FRONTEND=noninteractive
RUN sed -i 's/^Components: main$/Components: main contrib non-free non-free-firmware/' /etc/apt/sources.list.d/debian.sources && \
    apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libssl-dev cmake g++ clang libclang-dev curl ca-certificates nvidia-cuda-toolkit && \
    rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/usr/local/rustup \
    CARGO_HOME=/usr/local/cargo \
    PATH=/usr/local/cargo/bin:$PATH
RUN curl -fsSL https://sh.rustup.rs | sh -s -- -y --profile minimal
RUN apt-get update && apt-get install -y --no-install-recommends make && \
    rm -rf /var/lib/apt/lists/*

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
    --mount=type=cache,id=gralha-trixie-target,target=/app/target \
    set -eu; \
    cargo build --release --features "${GRALHA_FEATURES}"; \
    cp /app/target/release/gralha /tmp/gralha-bin; \
    mkdir -p /tmp/ort-libs; \
    find /app/target/release -maxdepth 3 -name 'libonnxruntime*.so*' -exec cp -a {} /tmp/ort-libs/ \;

FROM debian:trixie-slim

ENV DEBIAN_FRONTEND=noninteractive \
    NVIDIA_VISIBLE_DEVICES=all \
    NVIDIA_DRIVER_CAPABILITIES=compute,utility
RUN sed -i 's/^Components: main$/Components: main contrib non-free non-free-firmware/' /etc/apt/sources.list.d/debian.sources && \
    apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates ffmpeg curl wget libgomp1 libcudart12 libcublas12 libcublaslt12 && \
    rm -rf /var/lib/apt/lists/* && \
    (id -u 1000 >/dev/null 2>&1 || useradd -u 1000 -m appuser) && \
    mkdir -p /app/data /app/models /app/logs && \
    chown -R 1000:1000 /app

WORKDIR /app
COPY --from=builder /tmp/gralha-bin /usr/local/bin/gralha
COPY --from=builder /tmp/ort-libs/ /usr/local/lib/
RUN ldconfig

USER 1000:1000
EXPOSE 7860

ENTRYPOINT ["/usr/local/bin/gralha", "--base-dir", "/app", "serve"]
