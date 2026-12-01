//! Small HTTP client used to consult the global build server.

use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct ServerClient {
    pub base: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ArtifactLookup {
    pub key: String,
    pub hit: bool,
    #[serde(default)]
    pub size: Option<u64>,
}

impl ServerClient {
    pub fn new(base: impl Into<String>) -> Self {
        Self { base: base.into() }
    }

    pub fn lookup(&self, key: &str) -> Result<ArtifactLookup, String> {
        let (host, port) = parse_host(&self.base)?;
        let body = serde_json::json!({ "key": key }).to_string();
        let response = request(&host, port, "POST", "/v1/artifacts/lookup", Some(&body))?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    pub fn put(&self, key: &str, bytes: &[u8]) -> Result<(), String> {
        self.put_with_deps(key, bytes, &[])
    }

    pub fn put_with_deps(&self, key: &str, bytes: &[u8], deps: &[String]) -> Result<(), String> {
        let (host, port) = parse_host(&self.base)?;
        let response = request_bytes_with_deps(
            &host,
            port,
            "PUT",
            &format!("/v1/artifacts/{key}"),
            bytes,
            deps,
        )?;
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
        let (host, port) = parse_host(&self.base)?;
        let body = serde_json::json!({
            "id": id,
            "repo": repo,
            "path": path,
            "mode": mode,
            "host": "localhost",
            "capabilities": ["native", "cache"],
        })
        .to_string();
        let response = request(&host, port, "POST", "/v1/clients/register", Some(&body))?;
        serde_json::from_str(&response).map_err(|error| error.to_string())
    }

    pub fn heartbeat(&self, id: &str) -> Result<(), String> {
        let (host, port) = parse_host(&self.base)?;
        let response = request(
            &host,
            port,
            "POST",
            &format!("/v1/clients/{id}/heartbeat"),
            Some("{}"),
        )?;
        if response.contains("error") {
            Err(response)
        } else {
            Ok(())
        }
    }

    pub fn add_dependency(&self, client: &str, name: &str, checksum: &str) -> Result<(), String> {
        let (host, port) = parse_host(&self.base)?;
        let body = serde_json::json!({
            "name": name,
            "checksum": checksum,
            "kind": "module",
            "optimization": null,
            "target": null,
        })
        .to_string();
        let response = request(
            &host,
            port,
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

    pub fn get(&self, key: &str) -> Result<Vec<u8>, String> {
        let (host, port) = parse_host(&self.base)?;
        request_bytes(
            &host,
            port,
            "GET",
            &format!("/v1/artifacts/{key}/data"),
            &[],
        )
    }
}

fn parse_host(base: &str) -> Result<(String, u16), String> {
    let base = base
        .strip_prefix("http://")
        .unwrap_or(base)
        .trim_end_matches('/');
    let (host, port) = match base.rsplit_once(':') {
        Some((host, port)) => (
            host.to_string(),
            port.parse::<u16>().map_err(|error| error.to_string())?,
        ),
        None => (base.to_string(), 80),
    };
    Ok((host, port))
}

fn request(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> Result<String, String> {
    let request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.map(str::len).unwrap_or(0),
        body.unwrap_or("")
    );
    let mut stream = connect(host, port)?;
    stream
        .write_all(request.as_bytes())
        .map_err(|error| error.to_string())?;
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .map_err(|error| error.to_string())?;
    let text = String::from_utf8_lossy(&response).to_string();
    match text.split_once("\r\n\r\n") {
        Some((_, body)) => Ok(body.to_string()),
        None => Ok(text),
    }
}

fn request_bytes(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Vec<u8>, String> {
    request_bytes_with_deps(host, port, method, path, body, &[])
}

fn request_bytes_with_deps(
    host: &str,
    port: u16,
    method: &str,
    path: &str,
    body: &[u8],
    deps: &[String],
) -> Result<Vec<u8>, String> {
    let mut stream = connect(host, port)?;
    let deps = if deps.is_empty() {
        String::new()
    } else {
        format!("X-Saq-Deps: {}\r\n", deps.join(","))
    };
    let header = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}:{port}\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n",
        deps,
        body.len()
    );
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

fn connect(host: &str, port: u16) -> Result<TcpStream, String> {
    let address = format!("{host}:{port}");
    let stream = TcpStream::connect(&address).map_err(|error| error.to_string())?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    Ok(stream)
}
