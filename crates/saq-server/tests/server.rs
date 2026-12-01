use saq_server::{Server, ServerConfig};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

struct TestServer {
    addr: SocketAddr,
    handle: Option<saq_server::ServerHandle>,
    root: tempfile::TempDir,
}

impl TestServer {
    fn start(configure: impl FnOnce(&mut ServerConfig)) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut config = ServerConfig::default();
        config.bind = "127.0.0.1:0".into();
        config.root = root.path().to_string_lossy().to_string();
        configure(&mut config);
        let server = Server::bind(config).unwrap();
        let addr = server.addr;
        let handle = server.serve().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        Self {
            addr,
            handle: Some(handle),
            root,
        }
    }

    fn root(&self) -> PathBuf {
        self.root.path().to_path_buf()
    }

    fn request(&self, method: &str, path: &str, body: Option<&[u8]>) -> (u16, Vec<u8>) {
        let body = body.unwrap_or(&[]);
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let mut response = Vec::new();
        for attempt in 0..3 {
            response.clear();
            if let Ok(mut stream) = TcpStream::connect(self.addr) {
                if stream.write_all(request.as_bytes()).is_ok() && stream.write_all(body).is_ok() {
                    let _ = stream.read_to_end(&mut response);
                }
            }
            if response.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(20 * (attempt + 1)));
            }
        }
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .unwrap_or_else(|| panic!("empty server response after retries"));
        let header = String::from_utf8_lossy(&response[..split]);
        let status = header
            .split_whitespace()
            .nth(1)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        (status, response[split + 4..].to_vec())
    }

    fn json(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        let bytes = body.map(|body| serde_json::to_vec(&body).unwrap());
        let (status, response) = self.request(method, path, bytes.as_deref());
        let value = serde_json::from_slice(&response).unwrap_or(Value::Null);
        (status, value)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.stop();
        }
    }
}

fn register(server: &TestServer, id: &str) {
    let (status, body) = server.json(
        "POST",
        "/v1/clients/register",
        Some(json!({"id": id, "repo": "/tmp/repo", "mode": "native", "path": "/tmp/repo"})),
    );
    assert_eq!(status, 200, "{body}");
}

fn put(server: &TestServer, key: &str, data: &[u8]) {
    let (status, _) = server.request("PUT", &format!("/v1/artifacts/{key}"), Some(data));
    assert_eq!(status, 200);
}

#[test]
fn register_put_lookup_and_fetch() {
    let server = TestServer::start(|_| {});
    register(&server, "c1");
    put(&server, "artifact-1", b"hello cache");
    let (status, body) = server.json(
        "POST",
        "/v1/artifacts/lookup",
        Some(json!({"key":"artifact-1"})),
    );
    assert_eq!(status, 200);
    assert_eq!(body["hit"], true);
    assert_eq!(body["size"], 11);
    let (status, data) = server.request("GET", "/v1/artifacts/artifact-1/data", None);
    assert_eq!(status, 200);
    assert_eq!(data, b"hello cache");
    let (status, status_body) = server.json("GET", "/v1/status", None);
    assert_eq!(status, 200);
    assert_eq!(status_body["clients"], 1);
    assert_eq!(status_body["artifacts"], 1);
}

#[test]
fn deleting_client_moves_unreferenced_artifacts_to_trash_and_restore_works() {
    let server = TestServer::start(|_| {});
    register(&server, "c1");
    put(&server, "mod-a", b"object");
    let (status, _) = server.json(
        "POST",
        "/v1/clients/c1/dependencies",
        Some(json!({"name":"mod-a", "checksum":"mod-a", "kind":"module"})),
    );
    assert_eq!(status, 200);
    let (status, body) = server.json("DELETE", "/v1/clients/c1", None);
    assert_eq!(status, 200, "{body}");
    let (_, trash) = server.json("GET", "/v1/trash", None);
    assert_eq!(trash["trash"].as_object().unwrap().len(), 1);
    let (_, artifacts) = server.json("GET", "/v1/artifacts", None);
    assert_eq!(artifacts["artifacts"].as_object().unwrap().len(), 0);
    assert!(!server
        .root()
        .join("artifacts")
        .join("mo")
        .join("mod-a")
        .exists());
    let (status, _) = server.json("POST", "/v1/trash/restore/mod-a", None);
    assert_eq!(status, 200);
    let (_, artifacts) = server.json("GET", "/v1/artifacts", None);
    assert_eq!(artifacts["artifacts"].as_object().unwrap().len(), 1);
}

#[test]
fn pin_protects_from_gc_and_unpin_releases() {
    let server = TestServer::start(|_| {});
    put(&server, "pinned", b"keep me");
    let (status, _) = server.json(
        "POST",
        "/v1/artifacts/pinned/pin",
        Some(json!({"client":"owner"})),
    );
    assert_eq!(status, 200);
    let (_, report) = server.json("POST", "/v1/gc", Some(json!({})));
    assert_eq!(report["report"]["trashed"].as_array().unwrap().len(), 0);
    let (status, _) = server.json(
        "POST",
        "/v1/artifacts/pinned/unpin",
        Some(json!({"client":"owner"})),
    );
    assert_eq!(status, 200);
    let (_, report) = server.json("POST", "/v1/gc", Some(json!({})));
    assert_eq!(report["report"]["trashed"].as_array().unwrap().len(), 1);
}

#[test]
fn cache_limit_causes_cost_aware_eviction() {
    let server = TestServer::start(|config| {
        config.cache_size_bytes = 16;
    });
    register(&server, "c1");
    put(&server, "small", b"12345678");
    put(&server, "large", b"01234567890123456789");
    for key in ["small", "large"] {
        let (status, _) = server.json(
            "POST",
            "/v1/clients/c1/dependencies",
            Some(json!({"name":key, "checksum":key, "kind":"module"})),
        );
        assert_eq!(status, 200);
    }
    let (_, report) = server.json("POST", "/v1/gc", Some(json!({"dry_run": true})));
    assert!(!report["report"]["trashed"].as_array().unwrap().is_empty());
    let (_, report) = server.json("POST", "/v1/gc", Some(json!({})));
    assert!(!report["report"]["trashed"].as_array().unwrap().is_empty());
    let (_, status) = server.json("GET", "/v1/status", None);
    assert!(status["cache_bytes"].as_u64().unwrap() <= 16 || status["artifacts"] == 0);
}

#[test]
fn action_claims_are_deduplicated_across_concurrent_clients() {
    let server = TestServer::start(|_| {});
    let addr = server.addr;
    let results = Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut handles = Vec::new();
    for index in 0..16 {
        let results = Arc::clone(&results);
        handles.push(std::thread::spawn(move || {
            let body = serde_json::to_vec(&json!({"key":"same-action","client":format!("c{index}")})).unwrap();
            let mut stream = TcpStream::connect(addr).unwrap();
            let request = format!(
                "POST /v1/actions/claim HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(request.as_bytes()).unwrap();
            stream.write_all(&body).unwrap();
            let mut response = Vec::new();
            stream.read_to_end(&mut response).unwrap();
            let text = String::from_utf8_lossy(&response);
            let body = text.split("\r\n\r\n").nth(1).unwrap_or("");
            let value: Value = serde_json::from_str(body).unwrap();
            results.lock().unwrap().push(value["acquired"].as_bool().unwrap());
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }
    let acquired = results
        .lock()
        .unwrap()
        .iter()
        .filter(|value| **value)
        .count();
    assert_eq!(acquired, 1);
}

#[test]
fn dashboard_metrics_logs_and_config_are_reachable() {
    let server = TestServer::start(|_| {});
    let (status, page) = server.request("GET", "/", None);
    assert_eq!(status, 200);
    assert!(String::from_utf8_lossy(&page).contains("Saq Global Build Manager"));
    let (status, metrics) = server.request("GET", "/metrics", None);
    assert_eq!(status, 200);
    let metrics = String::from_utf8_lossy(&metrics);
    assert!(metrics.contains("saq_clients"));
    let (status, logs) = server.json("GET", "/v1/logs?limit=10", None);
    assert_eq!(status, 200);
    assert!(logs["logs"].is_array());
    let (status, config) = server.json("GET", "/v1/config", None);
    assert_eq!(status, 200);
    assert_eq!(config["pin_enabled"], true);
    let (status, _) = server.json(
        "PUT",
        "/v1/config",
        Some(json!({"bind":"127.0.0.1:0","root":"/tmp","cache_size_bytes":42,"log_size":100,"default_optimization":"O3","pin_enabled":false,"trash_enabled":false,"lease_seconds":5,"lease_grace_seconds":1,"max_concurrent_compiles":2})),
    );
    assert_eq!(status, 200);
    let (_, config) = server.json("GET", "/v1/config", None);
    assert_eq!(config["cache_size_bytes"], 42);
    assert_eq!(config["pin_enabled"], false);
}

#[test]
fn lease_expiry_releases_client() {
    let server = TestServer::start(|config| {
        config.lease_seconds = 0;
        config.lease_grace_seconds = 0;
    });
    register(&server, "ephemeral");
    std::thread::sleep(Duration::from_millis(2200));
    let (_, _) = server.json("POST", "/v1/gc", Some(json!({})));
    let (_, clients) = server.json("GET", "/v1/clients", None);
    assert_eq!(clients["clients"].as_object().unwrap().len(), 0);
}

#[test]
fn artifact_dependencies_are_reachable_from_client_roots() {
    let server = TestServer::start(|_| {});
    register(&server, "c1");
    put(&server, "object", b"object");
    put(&server, "runtime", b"runtime");
    let (status, _) = server.json(
        "POST",
        "/v1/artifacts/object/deps",
        Some(json!({"deps":["runtime"]})),
    );
    assert_eq!(status, 200);
    let (status, _) = server.json(
        "POST",
        "/v1/clients/c1/dependencies",
        Some(json!({"name":"object","checksum":"object","kind":"module"})),
    );
    assert_eq!(status, 200);
    let (_, report) = server.json("POST", "/v1/gc", Some(json!({})));
    assert_eq!(report["report"]["trashed"].as_array().unwrap().len(), 0);
    let (_, artifacts) = server.json("GET", "/v1/artifacts", None);
    assert_eq!(artifacts["artifacts"].as_object().unwrap().len(), 2);
}

#[test]
fn removing_one_dependency_does_not_remove_a_still_referenced_artifact() {
    let server = TestServer::start(|_| {});
    register(&server, "c1");
    register(&server, "c2");
    put(&server, "shared", b"shared");
    for client in ["c1", "c2"] {
        let (status, _) = server.json(
            "POST",
            &format!("/v1/clients/{client}/dependencies"),
            Some(json!({"name":"shared","checksum":"shared","kind":"module"})),
        );
        assert_eq!(status, 200);
    }
    let (status, _) = server.json("DELETE", "/v1/clients/c1/dependencies/shared", None);
    assert_eq!(status, 200);
    let (_, artifacts) = server.json("GET", "/v1/artifacts", None);
    assert_eq!(artifacts["artifacts"].as_object().unwrap().len(), 1);
    let (status, _) = server.json("DELETE", "/v1/clients/c2/dependencies/shared", None);
    assert_eq!(status, 200);
    let (_, artifacts) = server.json("GET", "/v1/artifacts", None);
    assert_eq!(artifacts["artifacts"].as_object().unwrap().len(), 0);
}

#[test]
fn state_survives_server_restart() {
    let root = tempfile::tempdir().unwrap();
    let config = {
        let mut config = ServerConfig::default();
        config.bind = "127.0.0.1:0".into();
        config.root = root.path().join("state").to_string_lossy().to_string();
        config
    };
    {
        let server = Server::bind(config.clone()).unwrap();
        let addr = server.addr;
        let handle = server.serve().unwrap();
        std::thread::sleep(Duration::from_millis(20));
        let helper = TestServer {
            addr,
            handle: Some(handle),
            root: tempfile::tempdir().unwrap(),
        };
        register(&helper, "persisted");
        put(&helper, "persisted-artifact", b"data");
    }
    let server = Server::bind(config).unwrap();
    let addr = server.addr;
    let handle = server.serve().unwrap();
    std::thread::sleep(Duration::from_millis(20));
    let helper = TestServer {
        addr,
        handle: Some(handle),
        root: tempfile::tempdir().unwrap(),
    };
    let (_, lookup) = helper.json(
        "POST",
        "/v1/artifacts/lookup",
        Some(json!({"key":"persisted-artifact"})),
    );
    assert_eq!(lookup["hit"], true);
    let (_, clients) = helper.json("GET", "/v1/clients", None);
    assert_eq!(clients["clients"].as_object().unwrap().len(), 1);
}

#[test]
fn expired_worker_lease_requeues_remote_action() {
    let server = TestServer::start(|config| {
        config.lease_seconds = 0;
        config.lease_grace_seconds = 0;
    });
    register(&server, "c1");
    let (status, _) = server.json(
        "POST",
        "/v1/workers/register",
        Some(json!({"id":"worker-1","capabilities":["native"]})),
    );
    assert_eq!(status, 200);
    let action = saq_common::protocol::RemoteCompileAction {
        key: "lease-action".into(),
        module: "app.main".into(),
        units: Vec::new(),
        options: saq_common::CompileOptions::default(),
        source_hash: "source".into(),
        interface_hash: "interface".into(),
        dependencies: Vec::new(),
        compiler_version: saq_common::compiler_version().into(),
        priority: 0,
        required_capabilities: Vec::new(),
        resource_cost: 1,
    };
    let (status, submitted) = server.json(
        "POST",
        "/v1/compile/actions",
        Some(json!({"client":"c1","action":action})),
    );
    assert_eq!(status, 200, "{submitted}");
    let (status, claim) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-1"})),
    );
    assert_eq!(status, 200);
    assert_eq!(claim["action"]["key"], "lease-action");

    std::thread::sleep(Duration::from_millis(1100));
    let (status, _) = server.json(
        "POST",
        "/v1/workers/register",
        Some(json!({"id":"worker-2","capabilities":["native"]})),
    );
    assert_eq!(status, 200);
    let (status, reclaimed) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-2"})),
    );
    assert_eq!(status, 200);
    assert_eq!(reclaimed["action"]["key"], "lease-action");
    let (status, record) = server.json("GET", "/v1/compile/actions/lease-action", None);
    assert_eq!(status, 200);
    assert_eq!(record["action"]["status"], "running");
    assert_eq!(record["action"]["worker"], "worker-2");
    assert_eq!(record["action"]["attempts"], 2);
}

#[test]
fn worker_scheduler_matches_capabilities_and_capacity() {
    let server = TestServer::start(|_| {});
    let action = |key: &str, priority: i32, caps: &[&str], cost: u32| {
        json!({
            "key": key,
            "module": "app.main",
            "units": [],
            "options": serde_json::to_value(saq_common::CompileOptions::default()).unwrap(),
            "source_hash": "source",
            "interface_hash": "interface",
            "dependencies": [],
            "compiler_version": saq_common::compiler_version(),
            "priority": priority,
            "required_capabilities": caps,
            "resource_cost": cost,
        })
    };
    for (key, priority, caps, cost) in [
        ("native-low", 1, &["native"][..], 1),
        ("special-high", 100, &["special"][..], 1),
        ("native-mid", 50, &["native"][..], 1),
        ("gpu-large", 200, &["gpu"][..], 4),
    ] {
        let (status, body) = server.json(
            "POST",
            "/v1/compile/actions",
            Some(json!({"client":"c1","action":action(key, priority, caps, cost)})),
        );
        assert_eq!(status, 200, "{body}");
    }
    for (id, caps, capacity) in [
        ("worker-native", vec!["native"], 1),
        ("worker-special", vec!["native", "special"], 2),
    ] {
        let (status, body) = server.json(
            "POST",
            "/v1/workers/register",
            Some(json!({"id":id,"capabilities":caps,"capacity":capacity})),
        );
        assert_eq!(status, 200, "{body}");
    }
    let (_, first) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-native"})),
    );
    assert_eq!(first["action"]["key"], "native-mid");
    let (_, second) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-special"})),
    );
    assert_eq!(second["action"]["key"], "special-high");
    let (_, third) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-special"})),
    );
    assert_eq!(third["action"]["key"], "native-low");
    let (_, fourth) = server.json(
        "POST",
        "/v1/compile/actions/claim",
        Some(json!({"worker":"worker-special"})),
    );
    assert!(
        fourth["action"].is_null(),
        "capacity was exceeded: {fourth}"
    );
    let (_, record) = server.json("GET", "/v1/compile/actions/gpu-large", None);
    assert_eq!(record["action"]["status"], "queued");
    assert_eq!(record["action"]["attempts"], 0);
}
