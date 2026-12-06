#[test]
fn dockerfile_uses_non_root_and_buildkit_cache() {
    let df = include_str!("../Dockerfile");
    assert!(
        df.contains("USER 1000:1000"),
        "Dockerfile deve executar como USER 1000:1000"
    );
    assert!(
        df.contains("ARG CMAKE_CUDA_ARCHITECTURES"),
        "Dockerfile deve expor ARG CMAKE_CUDA_ARCHITECTURES"
    );
    assert!(
        df.contains("--mount=type=cache,target=/usr/local/cargo/registry"),
        "Dockerfile deve usar cache BuildKit para registry Cargo"
    );
    assert!(
        df.contains("--mount=type=cache,target=/root/.cache/ort.pyke.io"),
        "Dockerfile deve usar cache BuildKit para ort.pyke.io"
    );
    assert!(
        df.contains("--mount=type=cache,id=gralha-trixie-target,target=/app/target"),
        "Dockerfile deve isolar cache BuildKit /app/target com id=gralha-trixie-target"
    );
}

#[test]
fn dockerfile_does_not_swallow_cargo_build_failures() {
    let df = include_str!("../Dockerfile");
    assert!(
        !df.contains("|| true"),
        "Dockerfile não deve mascarar falhas de compilação com '|| true'"
    );
    assert!(
        df.contains("COPY --from=builder /tmp/gralha-bin /usr/local/bin/gralha"),
        "Dockerfile deve copiar o binário preservado em /tmp/gralha-bin"
    );
}

#[test]
fn dockerfile_uses_debian_trixie_with_cuda124_abi() {
    let df = include_str!("../Dockerfile");
    assert!(
        df.contains("FROM debian:trixie-slim AS builder"),
        "Builder deve usar debian:trixie-slim"
    );
    assert!(
        df.contains("\nFROM debian:trixie-slim\n"),
        "Runtime deve usar debian:trixie-slim"
    );
    assert!(
        df.contains("nvidia-cuda-toolkit"),
        "Builder deve instalar nvidia-cuda-toolkit"
    );
    assert!(
        df.contains("libcudart12") && df.contains("libcublas12"),
        "Runtime deve instalar libcudart12 e libcublas12"
    );
    assert!(
        df.contains("NVIDIA_DRIVER_CAPABILITIES=compute,utility"),
        "Runtime deve declarar NVIDIA_DRIVER_CAPABILITIES=compute,utility"
    );
    let builder_section = df
        .split("\nFROM debian:trixie-slim\n")
        .next()
        .expect("seção builder presente");
    assert!(
        builder_section.split_whitespace().any(|tok| tok == "make"),
        "Stage builder deve instalar o pacote 'make' para o CMake Unix Makefiles"
    );
}
