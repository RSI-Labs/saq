//! Small HTTP client used to consult the global build server.

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use saq_common::protocol::{RemoteActionStatus, RemoteCompileAction};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct ServerClient {
    pub base: String,
    pub token: Option<String>,
    pub ca_cert: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct Endpoint {
    host: String,
    port: u16,
    secure: bool,
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactLookup {
    pub key: String,
    pub hit: bool,
    #[serde(default)]
    pub size: Option<u64>,
}

impl ServerClient {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            token: None,
            ca_cert: None,
        }
    }

    pub fn with_auth(
        base: impl Into<String>,
        token: Option<String>,
        ca_cert: Option<PathBuf>,
    ) -> Self {
        Self {
            base: base.into(),
            token,
            ca_cert,
        }
    }

    pub fn status(&self) -> Result<serde_json::Value, String> {
        self.get_json("/v1/status")
    }

    pub fn list_compile_actions(&self) -> Result<serde_json::Value, String> {
        self.get_json("/v1/compile/actions")
    }

    fn request(&self, method: &str, path: &str, body: Option<&str>) -> Result<String, String> {
        let endpoint = parse_endpoint(&self.base)?;
        request(
            &endpoint,
            self.token.as_deref(),
            self.ca_cert.as_deref(),
            method,
            path,
            body,
        )
    }

    fn request_bytes(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
        deps: &[String],
    ) -> Result<Vec<u8>, String> {
        let endpoint = parse_endpoint(&self.base)?;
        request_bytes_with_deps(
            &endpoint,
            self.token.as_deref(),
            self.ca_cert.as_deref(),
            method,
            path,
            body,
            deps,
        )
    }

    pub fn lookup(&self, key: &str) -> Result<ArtifactLookup, String> {
        let body = serde_json::json!({ "key": key }).to_string();
        let response = self.request("POST", "/v1/artifacts/lookup", Some(&body))?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<(), String> {
        self.put_with_deps(key, bytes, &[])
    }

    pub fn put_with_deps(&self, key: &str, bytes: &[u8], deps: &[String]) -> Result<(), String> {
        let response = self.request_bytes("PUT", &format!("/v1/artifacts/{key}"), bytes, deps)?;
        let text = String::from_utf8_lossy(&response);
        if text.starts_with("HTTP/1.1 2") || text.starts_with("HTTP/1.0 2") {
            Ok(())
        } else {
            Err(format!("server returned: {text}"))
        }
    }

    pub fn register_client(
        &self,
        id: &str,
        repo: &str,
        path: &str,
        mode: &str,
    ) -> Result<serde_json::Value, String> {
        let body = serde_json::json!({
            "id": id,
            "repo": repo,
            "path": path,
            "mode": mode,
            "host": "localhost",
            "capabilities": ["native", "cache"],
        })
        .to_string();
        let response = self.request("POST", "/v1/clients/register", Some(&body))?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    pub fn heartbeat(&self, id: &str) -> Result<(), String> {
        let response = self.request("POST", &format!("/v1/clients/{id}/heartbeat"), Some("{}"))?;
        if response.contains("error") {
            Err(response)
        } else {
            Ok(())
        }
    }

    pub fn remove_dependency(&self, client: &str, name: &str) -> Result<(), String> {
        let name = percent_encode(name);
        let response = self.request(
            "DELETE",
            &format!("/v1/clients/{client}/dependencies/{name}"),
            None,
        )?;
        if response.contains("\"error\"") {
            Err(response)
        } else {
            Ok(())
        }
    }

    pub fn references(&self) -> Result<serde_json::Value, String> {
        self.get_json("/v1/references")
    }

    pub fn add_dependency(&self, client: &str, name: &str, checksum: &str) -> Result<(), String> {
        let body = serde_json::json!({
            "name": name,
            "checksum": checksum,
            "kind": "module",
            "optimization": null,
            "target": null,
        })
        .to_string();
        let response = self.request(
            "POST",
            &format!("/v1/clients/{client}/dependencies"),
            Some(&body),
        )?;
        if response.contains("error") {
            Err(response)
        } else {
            Ok(())
        }
    }

    fn post_json(&self, path: &str, value: serde_json::Value) -> Result<serde_json::Value, String> {
        let body = value.to_string();
        let response = self.request("POST", path, Some(&body))?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    fn get_json(&self, path: &str) -> Result<serde_json::Value, String> {
        let response = self.request("GET", path, None)?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    pub fn register_worker(
        &self,
        id: &str,
        capabilities: &[String],
        capacity: u32,
    ) -> Result<serde_json::Value, String> {
        self.post_json(
            "/v1/workers/register",
            serde_json::json!({"id": id, "capabilities": capabilities, "capacity": capacity}),
        )
    }

    pub fn worker_heartbeat(&self, id: &str) -> Result<(), String> {
        let response = self.post_json(
            &format!("/v1/workers/{id}/heartbeat"),
            serde_json::json!({}),
        )?;
        if response.get("error").is_some() {
            Err(response.to_string())
        } else {
            Ok(())
        }
    }

    pub fn submit_remote_action(
        &self,
        client: &str,
        action: &RemoteCompileAction,
    ) -> Result<RemoteActionStatus, String> {
        let response = self.post_json(
            "/v1/compile/actions",
            serde_json::json!({"client": client, "action": action}),
        )?;
        response
            .get("action")
            .cloned()
            .ok_or_else(|| format!("invalid submit response: {response}"))
            .and_then(|action| {
                serde_json::from_value::<RemoteActionStatus>(action)
                    .map_err(|error| error.to_string())
            })
    }

    pub fn claim_remote_action(&self, worker: &str) -> Result<Option<RemoteCompileAction>, String> {
        let response = self.post_json(
            "/v1/compile/actions/claim",
            serde_json::json!({"worker": worker}),
        )?;
        match response.get("action") {
            Some(serde_json::Value::Null) | None => Ok(None),
            Some(action) => serde_json::from_value::<RemoteCompileAction>(action.clone())
                .map(Some)
                .map_err(|error| error.to_string()),
        }
    }

    pub fn remote_action_status(&self, key: &str) -> Result<RemoteActionStatus, String> {
        let response = self.get_json(&format!("/v1/compile/actions/{key}"))?;
        response
            .get("action")
            .cloned()
            .ok_or_else(|| format!("invalid action response: {response}"))
            .and_then(|action| {
                serde_json::from_value::<RemoteActionStatus>(action)
                    .map_err(|error| error.to_string())
            })
    }

    pub fn complete_remote_action(
        &self,
        key: &str,
        worker: &str,
        deps: &[String],
    ) -> Result<RemoteActionStatus, String> {
        let response = self.post_json(
            &format!("/v1/compile/actions/{key}/complete"),
            serde_json::json!({"worker": worker, "deps": deps}),
        )?;
        if let Some(error) = response.get("error") {
            return Err(error.to_string());
        }
        response
            .get("action")
            .cloned()
            .ok_or_else(|| format!("invalid complete response: {response}"))
            .and_then(|action| {
                serde_json::from_value::<RemoteActionStatus>(action)
                    .map_err(|error| error.to_string())
            })
    }

    pub fn fail_remote_action(
        &self,
        key: &str,
        worker: &str,
        error: &str,
    ) -> Result<RemoteActionStatus, String> {
        let response = self.post_json(
            &format!("/v1/compile/actions/{key}/fail"),
            serde_json::json!({"worker": worker, "error": error}),
        )?;
        if let Some(error) = response.get("error") {
            return Err(error.to_string());
        }
        response
            .get("action")
            .cloned()
            .ok_or_else(|| format!("invalid fail response: {response}"))
            .and_then(|action| {
                serde_json::from_value::<RemoteActionStatus>(action)
                    .map_err(|error| error.to_string())
            })
    }

    pub fn get(&self, key: &str) -> Result<Vec<u8>, String> {
        self.request_bytes("GET", &format!("/v1/artifacts/{key}/data"), &[], &[])
    }
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

fn parse_endpoint(base: &str) -> Result<Endpoint, String> {
    let (secure, rest) = if let Some(rest) = base.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = base.strip_prefix("http://") {
        (false, rest)
    } else {
        (false, base)
    };
    let rest = rest.trim_end_matches('/');
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>().map_err(|error| error.to_string())?,
        ),
        None => (rest.to_string(), if secure { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err("server URL has an empty host".into());
    }
    Ok(Endpoint { host, port, secure })
}

fn auth_header(token: Option<&str>) -> String {
    token
        .filter(|token| !token.is_empty())
        .map(|token| format!("Authorization: Bearer {token}\r\n"))
        .unwrap_or_default()
}

fn request(
    endpoint: &Endpoint,
    token: Option<&str>,
    ca_cert: Option<&std::path::Path>,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<String, String> {
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        endpoint.host,
        endpoint.port,
        auth_header(token),
        body.map(str::len).unwrap_or(0),
        body.unwrap_or("")
    );
    let mut last = String::new();
    for attempt in 0..3 {
        match request_once(endpoint, ca_cert, &request) {
            Ok(text) if !text.is_empty() => return Ok(text),
            Ok(_) => last = "empty server response".into(),
            Err(error) => last = error,
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(20 * (attempt as u64 + 1)));
        }
    }
    Err(last)
}

fn request_once(
    endpoint: &Endpoint,
    ca_cert: Option<&std::path::Path>,
    request: &str,
) -> Result<String, String> {
    let mut stream = connect(endpoint, ca_cert)?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&response).to_string();
    match text.split_once("\r\n\r\n") {
        Some((header, body)) => {
            if !header.starts_with("HTTP/1.1 2") && !header.starts_with("HTTP/1.0 2") {
                return Err(format!("server returned: {header} {body}"));
            }
            Ok(body.to_string())
        }
        None => Ok(text),
    }
}

fn request_bytes_with_deps(
    endpoint: &Endpoint,
    token: Option<&str>,
    ca_cert: Option<&std::path::Path>,
    method: &str,
    path: &str,
    body: &[u8],
    deps: &[String],
) -> Result<Vec<u8>, String> {
    let deps = if deps.is_empty() {
        String::new()
    } else {
        format!("X-Saq-Deps: {}\r\n", deps.join(","))
    };
    let header = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\n{}{}Content-Length: {}\r\nConnection: close\r\n\r\n",
        endpoint.host,
        endpoint.port,
        deps,
        auth_header(token),
        body.len()
    );
    let mut last = String::new();
    for attempt in 0..3 {
        match request_bytes_once(endpoint, ca_cert, method, &header, body) {
            Ok(response) if !response.is_empty() => return Ok(response),
            Ok(_) => last = "empty server response".into(),
            Err(error) => last = error,
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(20 * (attempt as u64 + 1)));
        }
    }
    Err(last)
}

fn request_bytes_once(
    endpoint: &Endpoint,
    ca_cert: Option<&std::path::Path>,
    method: &str,
    header: &str,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    let mut stream = connect(endpoint, ca_cert)?;
    stream
        .write_all(header.as_bytes())
        .map_err(|error| error.to_string())?;
    stream.write_all(body).map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    if method == "GET" {
        if let Some(index) = find_headers_end(&response) {
            let header = String::from_utf8_lossy(&response[..index]).to_string();
            if !header.starts_with("HTTP/1.1 2") && !header.starts_with("HTTP/1.0 2") {
                return Err(format!("server returned: {header}"));
            }
            return Ok(response[index..].to_vec());
        }
    }
    Ok(response)
}

fn find_headers_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn connect(
    endpoint: &Endpoint,
    ca_cert: Option<&std::path::Path>,
) -> Result<Box<dyn ReadWrite>, String> {
    let address = format!("{}:{}", endpoint.host, endpoint.port);
    let stream = TcpStream::connect(&address).map_err(|error| error.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    if !endpoint.secure {
        return Ok(Box::new(stream));
    }
    let ca_cert = ca_cert.ok_or_else(|| {
        "https server requires --ca-cert or ServerClient::with_auth CA certificate".to_string()
    })?;
    let mut reader = BufReader::new(File::open(ca_cert).map_err(|error| error.to_string())?);
    let mut roots = RootCertStore::empty();
    for cert in rustls_pemfile::certs(&mut reader) {
        let cert = cert.map_err(|error| error.to_string())?;
        roots.add(cert).map_err(|error| error.to_string())?;
    }
    if roots.is_empty() {
        return Err("CA certificate file contains no certificates".into());
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| error.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let server_name = ServerName::try_from(endpoint.host.clone())
        .map_err(|error| format!("invalid TLS server name `{}`: {error}", endpoint.host))?;
    let connection =
        ClientConnection::new(Arc::new(config), server_name).map_err(|error| error.to_string())?;
    Ok(Box::new(StreamOwned::new(connection, stream)))
}
