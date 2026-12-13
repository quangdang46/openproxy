//! IO tests for the std-backed `utils` helpers (fs read, process probe,
//! TCP port probe/poll). Clipboard and stdin prompts are not exercised here.

use openproxy_cli::utils::{is_pid_alive, is_port_in_use, read_pid_record, wait_for_port_free};
use serde_json::json;
use std::net::TcpListener;
use std::time::Instant;

fn temp_pid_file(contents: &str) -> std::path::PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!("openproxy-cli-utils-io-{}.pid", std::process::id()));
    std::fs::write(&p, contents).expect("write temp pid file");
    p
}

#[test]
fn read_pid_record_valid_and_missing() {
    let path =
        temp_pid_file(r#"{"cliPid": 4242, "serverPid": 4243, "port": 20128, "exe": "node"}"#);
    let rec = read_pid_record(json!(path.to_str().unwrap()))
        .expect("read ok")
        .expect("record present");
    assert_eq!(rec["cliPid"], 4242);
    assert_eq!(rec["serverPid"], 4243);
    assert_eq!(rec["port"], 20128);
    assert_eq!(rec["exe"], "node");
    let _ = std::fs::remove_file(&path);

    // Missing file -> Ok(None), never an error.
    let missing = std::env::temp_dir().join("openproxy-cli-utils-io-missing-xyz.pid");
    assert_eq!(
        read_pid_record(json!(missing.to_str().unwrap())).unwrap(),
        None
    );

    // Non-string path -> Ok(None).
    assert_eq!(read_pid_record(json!(42)).unwrap(), None);
}

#[test]
fn is_pid_alive_self() {
    let v = is_pid_alive(json!(std::process::id()), None).expect("alive check ok");
    assert_eq!(v, json!(true));

    // Invalid pid -> false (no probe).
    assert_eq!(is_pid_alive(json!("nope"), None).unwrap(), json!(false));
    assert_eq!(is_pid_alive(json!(0), None).unwrap(), json!(false));
}

#[test]
fn is_port_in_use_bound_then_free() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().unwrap().port();

    let in_use = is_port_in_use(json!(port), None, None).expect("probe ok");
    assert_eq!(in_use, json!(true), "bound port reports in use");

    drop(listener);
    // A just-closed listener port can linger in TIME_WAIT on some hosts;
    // poll briefly until the probe reports free instead of asserting once.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let free = is_port_in_use(json!(port), None, None).expect("probe ok");
        if free == json!(false) {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "closed port never reported free"
        );
        std::thread::sleep(std::time::Duration::from_millis(25));
    }

    // Invalid port -> plain Err.
    assert!(is_port_in_use(json!("http"), None, None).is_err());
    assert!(is_port_in_use(json!(70000), None, None).is_err());
}

#[test]
fn wait_for_port_free_closed_port_quickly() {
    // A port with nothing listening: get one by binding then dropping.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind listener");
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let start = Instant::now();
    let v = wait_for_port_free(
        json!(port),
        Some(json!({"timeoutMs": 500, "intervalMs": 10})),
    )
    .expect("wait ok");
    assert_eq!(v, json!(true));
    assert!(
        start.elapsed() < std::time::Duration::from_millis(450),
        "free port returns well before the timeout"
    );
}
