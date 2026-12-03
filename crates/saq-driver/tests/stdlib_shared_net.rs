#![cfg(target_os = "macos")]

use saq_common::CompileOptions;
use saq_driver::{build_executable, SourceUnit};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn build(directory: &std::path::Path, name: &str, source: &str) -> std::path::PathBuf {
    let executable = directory.join(name);
    let result = build_executable(
        vec![SourceUnit::new(format!("{name}.saq"), source)],
        &executable,
        &CompileOptions::default(),
        directory,
    );
    assert!(!result.has_errors(), "{:?}", result.diagnostics);
    executable
}

#[test]
fn shared_memory_is_visible_across_processes() {
    let directory = tempfile::tempdir().unwrap();
    let name = format!("saq-shared-{}", std::process::id());
    let writer = build(
        directory.path(),
        "writer",
        &format!(
            r#"module test.shm_writer;
import std.shared;
fn main() -> i64 {{
    let memory = std.shared.create("{name}", 64);
    std.shared.write(&memory, 0, 42);
    std.shared.close(memory);
    return 0;
}}
"#
        ),
    );
    let reader = build(
        directory.path(),
        "reader",
        &format!(
            r#"module test.shm_reader;
import std.shared;
fn main() -> i64 {{
    let memory = std.shared.open("{name}", 64);
    print(std.shared.read(&memory, 0));
    print("\n");
    std.shared.close(memory);
    std.shared.unlink("{name}");
    return 0;
}}
"#
        ),
    );
    let status = Command::new(&writer).status().expect("run writer");
    assert!(status.success(), "{status:?}");
    let output = Command::new(&reader).output().expect("run reader");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "42\n");
}

#[test]
fn network_client_connects_sends_and_receives() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = [0u8; 4];
        stream.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"ping");
        stream.write_all(b"pong").unwrap();
    });
    let client = build(
        directory.path(),
        "client",
        &format!(
            r#"module test.net_client;
import std.net;
fn main() -> i64 {{
    let socket = std.net.connect("127.0.0.1", {port});
    print(socket >= 0); print("\n");
    print(std.net.send(socket, "ping")); print("\n");
    print(std.net.recv(socket, 16)); print("\n");
    std.net.close(socket);
    return 0;
}}
"#
        ),
    );
    let output = Command::new(&client).output().expect("run client");
    server.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\n4\npong\n");
}

#[test]
fn network_connect_failure_is_reported() {
    let directory = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let client = build(
        directory.path(),
        "failed_client",
        &format!(
            r#"module test.net_fail;
import std.net;
fn main() -> i64 {{
    let socket = std.net.connect("127.0.0.1", {port});
    print(socket < 0);
    print("\n");
    return 0;
}}
"#
        ),
    );
    let output = Command::new(&client).output().expect("run failed client");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\n");
}

#[test]
fn network_server_accepts_loopback_client() {
    let directory = tempfile::tempdir().unwrap();
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let server_path = build(
        directory.path(),
        "server",
        &format!(
            r#"module test.net_server;
import std.net;
fn main() -> i64 {{
    let listener = std.net.listen("127.0.0.1", {port});
    let client = std.net.accept(listener);
    let request = std.net.recv(client, 16);
    print(request); print("\n");
    print(std.net.send(client, "pong")); print("\n");
    std.net.close(client);
    std.net.close(listener);
    return 0;
}}
"#
        ),
    );
    let child = Command::new(&server_path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn server");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match TcpStream::connect(("127.0.0.1", port)) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
                let _ = error;
            }
            Err(error) => panic!("server did not start listening: {error}"),
        }
    };
    stream.write_all(b"ping").unwrap();
    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"pong");
    drop(stream);
    let output = child.wait_with_output().expect("wait server");
    assert!(output.status.success(), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("ping\n4\n"),
        "{:?}",
        output
    );
}

#[test]
fn network_server_failures_are_reported() {
    let directory = tempfile::tempdir().unwrap();
    let client = build(
        directory.path(),
        "server_failure",
        r#"module test.net_server_failure;
import std.net;
fn main() -> i64 {
    let listener = std.net.listen("127.0.0.1", -1);
    print(listener < 0);
    print("\n");
    print(std.net.accept(-1) < 0);
    print("\n");
    return 0;
}
"#,
    );
    let output = Command::new(&client).output().expect("run failure");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\ntrue\n");
}

#[test]
fn udp_loopback_send_and_recv() {
    let directory = tempfile::tempdir().unwrap();
    let server = UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let mut buffer = [0u8; 16];
        let (size, peer) = server.recv_from(&mut buffer).unwrap();
        assert_eq!(&buffer[..size], b"ping");
        server.send_to(b"pong", peer).unwrap();
    });
    let client = build(
        directory.path(),
        "udp_client",
        &format!(
            r#"module test.udp_client;
import std.net;
fn main() -> i64 {{
    let socket = std.net.udp_socket();
    print(socket >= 0); print("\n");
    print(std.net.udp_send(socket, "127.0.0.1", {port}, "ping")); print("\n");
    print(std.net.udp_recv(socket, 16)); print("\n");
    std.net.udp_close(socket);
    return 0;
}}
"#
        ),
    );
    let output = Command::new(&client).output().expect("run udp client");
    handle.join().unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "true\n4\npong\n");
}

#[test]
fn udp_failures_are_reported() {
    let directory = tempfile::tempdir().unwrap();
    let client = build(
        directory.path(),
        "udp_failure",
        r#"module test.udp_failure;
import std.net;
fn main() -> i64 {
    print(std.net.udp_bind("127.0.0.1", -1) < 0); print("\n");
    print(std.net.udp_send(-1, "127.0.0.1", 1, "x") < 0); print("\n");
    print(len(std.net.udp_recv(-1, 16)) == 0); print("\n");
    return 0;
}
"#,
    );
    let output = Command::new(&client).output().expect("run udp failure");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "true\ntrue\ntrue\n"
    );
}
