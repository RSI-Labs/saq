#![cfg(target_os = "macos")]

use saq_common::CompileOptions;
use saq_driver::{build_executable, SourceUnit};
use std::io::{Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::process::Command;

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
    let server = build(
        directory.path(),
        "server",
        &format!(
            r#"module test.net_server;
import std.net;
fn main() -> i64 {{
    let listener = std.net.listen("127.0.0.1", {port});
    let client = std.net.connect("127.0.0.1", {port});
    let server = std.net.accept(listener);
    print(std.net.send(client, "ping")); print("\n");
    print(std.net.recv(server, 16)); print("\n");
    print(std.net.send(server, "pong")); print("\n");
    print(std.net.recv(client, 16)); print("\n");
    std.net.close(client);
    std.net.close(server);
    std.net.close(listener);
    return 0;
}}
"#
        ),
    );
    let output = Command::new(&server).output().expect("run server");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "4\nping\n4\npong\n"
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

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn generate_pkcs12(directory: &std::path::Path) -> std::path::PathBuf {
    let config = directory.join("openssl.cnf");
    std::fs::write(
        &config,
        r#"[req]
distinguished_name=dn
x509_extensions=v3
prompt=no
[dn]
CN=localhost
[v3]
subjectAltName=DNS:localhost,IP:127.0.0.1
basicConstraints=critical,CA:TRUE
keyUsage=critical,digitalSignature,keyEncipherment,keyCertSign
extendedKeyUsage=serverAuth
"#,
    )
    .unwrap();
    let key = directory.join("key.pem");
    let cert = directory.join("cert.pem");
    let p12 = directory.join("server.p12");
    let status = Command::new("/usr/bin/openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
        ])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .arg("-config")
        .arg(&config)
        .output()
        .expect("run openssl req");
    assert!(status.status.success(), "{status:?}");
    let status = Command::new("/usr/bin/openssl")
        .args(["pkcs12", "-export"])
        .arg("-out")
        .arg(&p12)
        .arg("-inkey")
        .arg(&key)
        .arg("-in")
        .arg(&cert)
        .args(["-passout", "pass:saqtest"])
        .output()
        .expect("run openssl pkcs12");
    assert!(status.status.success(), "{status:?}");
    p12
}

#[test]
fn nonblocking_socket_helpers_report_readiness() {
    let directory = tempfile::tempdir().unwrap();
    let port = free_port();
    let closed_port = free_port();
    let program = build(
        directory.path(),
        "nonblocking",
        &format!(
            r#"module test.nonblocking;
import std.net;
fn main() -> i64 {{
    let listener = std.net.listen("127.0.0.1", {port});
    let socket = std.net.connect_timeout("127.0.0.1", {port}, 1000);
    print(socket > 0); print("\n");
    print(std.net.set_nonblocking(socket, true)); print("\n");
    print(std.net.wait_readable(socket, 50)); print("\n");
    print(len(std.net.try_recv(socket, 16))); print("\n");
    let server = std.net.accept(listener);
    print(server > 0); print("\n");
    print(std.net.send(server, "hi")); print("\n");
    print(std.net.wait_readable(socket, 2000)); print("\n");
    print(std.net.try_recv(socket, 16)); print("\n");
    print(std.net.try_send(socket, "ping")); print("\n");
    print(std.net.wait_writable(socket, 0)); print("\n");
    print(std.net.recv(server, 16)); print("\n");
    print(std.net.set_nonblocking(socket, false)); print("\n");
    print(std.net.connect_timeout("127.0.0.1", {closed_port}, 100) < 0); print("\n");
    print(std.net.set_nonblocking(-1, true)); print("\n");
    print(std.net.wait_readable(-1, 10)); print("\n");
    print(len(std.net.try_recv(-1, 16))); print("\n");
    std.net.close(socket);
    std.net.close(server);
    std.net.close(listener);
    return 0;
}}
"#
        ),
    );
    let output = Command::new(&program).output().expect("run nonblocking");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "true\n1\nfalse\n0\ntrue\n2\ntrue\nhi\n4\ntrue\nping\n1\ntrue\n-1\nfalse\n0\n"
    );
}

#[test]
fn tls_loopback_accepts_insecure_and_rejects_untrusted_certificate() {
    let directory = tempfile::tempdir().unwrap();
    let p12 = generate_pkcs12(directory.path());
    let port = free_port();
    let bad_port = free_port();
    let program = build(
        directory.path(),
        "tls_loopback",
        &format!(
            r#"module test.tls_loopback;
import std.net;
fn main() -> i64 {{
    let listener = std.net.tls_server("127.0.0.1", {port}, "{}", "saqtest");
    print(listener > 0); print("\n");
    let client = std.net.tls_connect_insecure("127.0.0.1", {port}, "localhost", 5000);
    print(client > 0); print("\n");
    let server = std.net.tls_accept(listener, 5000);
    print(server > 0); print("\n");
    print(std.net.tls_send(client, "ping")); print("\n");
    print(std.net.tls_recv(server, 16)); print("\n");
    print(std.net.tls_send(server, "pong")); print("\n");
    print(std.net.tls_recv(client, 16)); print("\n");
    std.net.tls_close(client);
    std.net.tls_close(server);
    std.net.tls_listener_close(listener);

    let untrusted = std.net.tls_server("127.0.0.1", {bad_port}, "{}", "saqtest");
    print(untrusted > 0); print("\n");
    print(std.net.tls_connect("127.0.0.1", {bad_port}, "localhost", 800)); print("\n");
    print(std.net.tls_accept(untrusted, 800)); print("\n");
    std.net.tls_listener_close(untrusted);
    return 0;
}}
"#,
            p12.display(),
            p12.display()
        ),
    );
    let output = Command::new(&program).output().expect("run tls loopback");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "true\ntrue\ntrue\n4\nping\n4\npong\ntrue\n-1\n-1\n"
    );
}

#[test]
fn tls_repeated_loopback_sessions_close_cleanly() {
    let directory = tempfile::tempdir().unwrap();
    let p12 = generate_pkcs12(directory.path());
    let port = free_port();
    let program = build(
        directory.path(),
        "tls_repeat",
        &format!(
            r#"module test.tls_repeat;
import std.net;
fn main() -> i64 {{
    let listener = std.net.tls_server("127.0.0.1", {port}, "{}", "saqtest");
    let mut round = 0;
    while round < 8 {{
        let client = std.net.tls_connect_insecure("127.0.0.1", {port}, "localhost", 5000);
        let server = std.net.tls_accept(listener, 5000);
        if std.net.tls_send(client, "ping") != 4 {{ return 1; }}
        if std.net.tls_recv(server, 16) != "ping" {{ return 2; }}
        if std.net.tls_send(server, "pong") != 4 {{ return 3; }}
        if std.net.tls_recv(client, 16) != "pong" {{ return 4; }}
        std.net.tls_close(client);
        std.net.tls_close(server);
        round = round + 1;
    }}
    std.net.tls_listener_close(listener);
    print(round);
    print("\n");
    return 0;
}}
"#,
            p12.display()
        ),
    );
    let output = Command::new(&program).output().expect("run tls repeat");
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "8\n");
}
