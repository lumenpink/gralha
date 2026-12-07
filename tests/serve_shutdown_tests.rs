use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local_addr").port()
}

fn wait_until_listening(addr: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(addr).is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

#[test]
fn serve_exits_with_zero_on_sigterm() {
    let tmp = TempDir::new().expect("tempdir");
    let addr = format!("127.0.0.1:{}", free_port());

    let mut child = Command::new(env!("CARGO_BIN_EXE_gralha"))
        .args(["--base-dir"])
        .arg(tmp.path())
        .arg("serve")
        .env("GRALHA_BIND_ADDR", &addr)
        .env("GRALHA_DEV_DEFAULT_USER", "teste")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn gralha serve");

    assert!(
        wait_until_listening(&addr, Duration::from_secs(10)),
        "gralha serve não escutou em {addr}"
    );

    let pid = child.id().to_string();
    let kill_status = Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .expect("enviar SIGTERM");
    assert!(kill_status.success(), "kill -TERM falhou");

    let deadline = Instant::now() + Duration::from_secs(5);
    let exit_status = loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("gralha serve não encerrou em 5s após SIGTERM");
        }
        std::thread::sleep(Duration::from_millis(50));
    };

    assert!(
        exit_status.success(),
        "esperava saída limpa (código 0) ao receber SIGTERM, obteve {exit_status:?}"
    );
}
