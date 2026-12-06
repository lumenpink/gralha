use std::process::Command;

fn bin_path() -> &'static str {
    env!("CARGO_BIN_EXE_gralha")
}

#[test]
fn crate_exports_non_empty_version() {
    assert!(!gralha::VERSION.trim().is_empty());
    assert_eq!(gralha::VERSION, env!("CARGO_PKG_VERSION"));
}

#[test]
fn cli_version_matches_version_file() {
    let expected = include_str!("../VERSION").trim();
    let out = Command::new(bin_path())
        .arg("--version")
        .output()
        .expect("executar gralha --version");
    assert!(out.status.success(), "--version falhou: {:?}", out.status);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(expected),
        "esperado '{expected}' em '{stdout}'"
    );
}

#[test]
fn cli_version_json_emits_structured_manifest() {
    let expected = include_str!("../VERSION").trim();
    let out = Command::new(bin_path())
        .args(["--version", "--json"])
        .output()
        .expect("executar gralha --version --json");
    assert!(
        out.status.success(),
        "--version --json falhou: {:?}",
        out.status
    );
    let val: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("stdout deve ser JSON válido");
    assert_eq!(val["name"], "gralha");
    assert_eq!(val["version"], expected);
    assert_eq!(val["pkg_version"], gralha::VERSION);
    assert!(val["features"].is_array());
    let comps = val["components"]
        .as_array()
        .expect("components deve ser array");
    assert!(!comps.is_empty());
    assert!(comps.iter().any(|c| c["name"] == "axum"));
    assert!(comps.iter().any(|c| c["name"] == "rusqlite"));
    assert!(!comps.iter().any(|c| c["name"] == "dav-server"));
}

#[test]
fn cli_version_all_lists_components() {
    let out = Command::new(bin_path())
        .args(["--version", "--all"])
        .output()
        .expect("executar gralha --version --all");
    assert!(
        out.status.success(),
        "--version --all falhou: {:?}",
        out.status
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("gralha"));
    assert!(stdout.contains("axum"));
    assert!(stdout.contains("rusqlite"));
    assert!(!stdout.contains("dav-server"));
}
