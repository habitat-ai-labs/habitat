//! The broker's HTTP proxy: the only way out for an agent in a VM.
//!
//! It listens on `127.0.0.1` and understands the two forms clients use with
//! an HTTP proxy:
//!
//! - `CONNECT host:port`, for HTTPS and anything else over TCP. The broker
//!   checks the host and then only relays bytes: it cannot see or change
//!   encrypted traffic.
//! - `GET http://host/path` and other methods with a full URL. The broker
//!   checks the host and forwards the request. If a header holds a secret
//!   placeholder, `{{secret:NAME}}`, the broker replaces it with the value
//!   and sends the request over HTTPS. The agent never sees the value: it is
//!   removed again from the response if the server echoes it.
//!
//! A secret is used only on its own domains, and only by agents granted it.
//! Every request is appended to the egress log (one JSON line each, never
//! with secret values).

use crate::EgressPolicy;
use serde::Serialize;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A secret the proxy may put into requests.
#[derive(Clone)]
pub struct Secret {
    /// Name used in placeholders.
    pub name: String,
    /// The value. Never logged.
    pub value: String,
    /// Hosts where it may be sent (and their subdomains).
    pub domains: Vec<String>,
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("name", &self.name)
            .field("domains", &self.domains)
            .finish_non_exhaustive()
    }
}

/// How the proxy behaves.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// Hosts the agent may reach.
    pub policy: EgressPolicy,
    /// Secrets the agent was granted.
    pub secrets: Vec<Secret>,
    /// Where to append one JSON line per request.
    pub log: Option<PathBuf>,
    /// Scheme for requests that carry a secret; always `https` outside tests.
    pub secret_scheme: &'static str,
}

impl ProxyConfig {
    /// A proxy that allows `policy`, with no secrets and no log.
    pub fn new(policy: EgressPolicy) -> Self {
        Self {
            policy,
            secrets: Vec::new(),
            log: None,
            secret_scheme: "https",
        }
    }
}

/// A running proxy. Stops when dropped.
pub struct Proxy {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl Proxy {
    /// Starts listening on a free port of `127.0.0.1`.
    pub fn start(config: ProxyConfig) -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let stop = Arc::new(AtomicBool::new(false));
        let config = Arc::new(config);
        let log = Arc::new(Mutex::new(()));
        let stopping = Arc::clone(&stop);
        thread::spawn(move || {
            for stream in listener.incoming() {
                if stopping.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let config = Arc::clone(&config);
                let log = Arc::clone(&log);
                thread::spawn(move || {
                    let _ = handle(stream, &config, &log);
                });
            }
        });
        Ok(Self { port, stop })
    }

    /// The port it listens on.
    pub fn port(&self) -> u16 {
        self.port
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Wake the accept loop so it sees the flag.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
    }
}

/// One line of the egress log.
#[derive(Serialize)]
struct Entry<'a> {
    at: String,
    method: &'a str,
    host: &'a str,
    port: u16,
    allowed: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    secrets: Vec<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

fn record(config: &ProxyConfig, lock: &Mutex<()>, entry: &Entry<'_>) {
    let Some(path) = &config.log else { return };
    let Ok(mut line) = serde_json::to_string(entry) else {
        return;
    };
    line.push('\n');
    let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

fn now() -> String {
    habitat_core::history::now()
}

const MAX_HEAD: usize = 64 * 1024;
const MAX_BODY: u64 = 64 * 1024 * 1024;

fn handle(stream: TcpStream, config: &ProxyConfig, lock: &Mutex<()>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(60)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut out = stream;
    let mut head = Vec::new();
    loop {
        let mut line = Vec::new();
        if reader.read_until(b'\n', &mut line)? == 0 {
            return Ok(());
        }
        head.extend_from_slice(&line);
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        if head.len() > MAX_HEAD {
            return reply(&mut out, 431, "request head too large");
        }
    }
    let text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = text.lines();
    let first = lines.next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        return reply(&mut out, 400, "bad request");
    };
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, 443);
        let allowed =
            config.policy.permits(&host) && (!config.policy.registries_only || port == 443);
        record(
            config,
            lock,
            &Entry {
                at: now(),
                method,
                host: &host,
                port,
                allowed,
                secrets: Vec::new(),
                status: None,
                reason: (!allowed).then_some("not in the allowed domains"),
            },
        );
        if !allowed {
            return reply(&mut out, 403, &denied(&host));
        }
        let upstream = match connect(&host, port) {
            Ok(s) => s,
            Err(e) => return reply(&mut out, 502, &format!("cannot reach {host}:{port}: {e}")),
        };
        out.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
        // Bytes the client sent right after the head belong to the tunnel.
        let pending = reader.buffer().to_vec();
        return tunnel(reader.into_inner(), out, upstream, &pending);
    }

    let Some(rest) = target.strip_prefix("http://") else {
        return reply(
            &mut out,
            400,
            "use this proxy with full http:// URLs or CONNECT (set HTTP_PROXY and HTTPS_PROXY)",
        );
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = split_host_port(authority, 80);

    // Secret placeholders in headers.
    let mut used: Vec<&Secret> = Vec::new();
    let mut problem: Option<String> = None;
    let mut forwarded: Vec<(String, String)> = Vec::new();
    for (name, value) in &headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "host"
                | "connection"
                | "proxy-connection"
                | "keep-alive"
                | "proxy-authorization"
                | "content-length"
                | "transfer-encoding"
                | "upgrade"
                | "te"
        ) {
            continue;
        }
        let mut value = value.clone();
        while let Some(start) = value.find("{{secret:") {
            let Some(end) = value[start..].find("}}").map(|e| start + e) else {
                break;
            };
            let secret_name = value[start + 9..end].trim().to_owned();
            match config.secrets.iter().find(|s| s.name == secret_name) {
                Some(secret) if EgressPolicy::allow(secret.domains.clone()).permits(&host) => {
                    value.replace_range(start..end + 2, &secret.value);
                    if !used.iter().any(|s| s.name == secret.name) {
                        used.push(secret);
                    }
                }
                Some(_) => {
                    problem = Some(format!(
                        "the secret `{secret_name}` may not be sent to {host}"
                    ));
                    break;
                }
                None => {
                    problem = Some(format!(
                        "no secret `{secret_name}` was granted to this agent"
                    ));
                    break;
                }
            }
        }
        forwarded.push((name.clone(), value));
    }
    if config.policy.registries_only {
        problem = Some("package registries require CONNECT on port 443".into());
    }
    let allowed = problem.is_none() && config.policy.permits(&host);
    let reason = problem
        .clone()
        .or_else(|| (!config.policy.permits(&host)).then(|| denied(&host)));
    let names: Vec<&str> = used.iter().map(|s| s.name.as_str()).collect();
    if !allowed {
        record(
            config,
            lock,
            &Entry {
                at: now(),
                method,
                host: &host,
                port,
                allowed,
                secrets: names,
                status: None,
                reason: reason.as_deref(),
            },
        );
        return reply(&mut out, 403, reason.as_deref().unwrap_or("not allowed"));
    }

    let length: u64 = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    if length > MAX_BODY {
        return reply(&mut out, 413, "request body too large");
    }
    let mut body = Vec::new();
    (&mut reader).take(length).read_to_end(&mut body)?;

    let url = if used.is_empty() {
        format!("http://{authority}{path}")
    } else {
        // A secret only ever travels encrypted.
        let port = if port == 80 { 443 } else { port };
        let scheme = config.secret_scheme;
        if (scheme == "https" && port == 443) || (scheme == "http" && port == 80) {
            format!("{scheme}://{host}{path}")
        } else {
            format!("{scheme}://{host}:{port}{path}")
        }
    };
    let status = forward(&mut out, method, &url, &forwarded, body, &used);
    record(
        config,
        lock,
        &Entry {
            at: now(),
            method,
            host: &host,
            port,
            allowed,
            secrets: names,
            status: status.as_ref().ok().copied(),
            reason: status.as_ref().err().map(String::as_str),
        },
    );
    if let Err(e) = status {
        return reply(&mut out, 502, &e);
    }
    Ok(())
}

fn forward(
    out: &mut TcpStream,
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Vec<u8>,
    used: &[&Secret],
) -> Result<u16, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(120)))
        .build()
        .into();
    let mut request = ureq::http::Request::builder().method(method).uri(url);
    for (k, v) in headers {
        request = request.header(k, v);
    }
    let request = request.body(body).map_err(|e| e.to_string())?;
    let mut response = agent.run(request).map_err(|e| e.to_string())?;
    let status = response.status();
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_BODY)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    // A server that echoes a secret back must not hand it to the agent.
    for secret in used {
        if !secret.value.is_empty() {
            bytes = replace_all(
                &bytes,
                secret.value.as_bytes(),
                format!("[secret:{}]", secret.name).as_bytes(),
            );
        }
    }
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    );
    for (k, v) in response.headers() {
        let name = k.as_str();
        if matches!(
            name,
            "content-length" | "transfer-encoding" | "connection" | "keep-alive"
        ) {
            continue;
        }
        if let Ok(v) = v.to_str() {
            head.push_str(&format!("{name}: {v}\r\n"));
        }
    }
    head.push_str(&format!(
        "content-length: {}\r\nconnection: close\r\n\r\n",
        bytes.len()
    ));
    out.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&bytes).map_err(|e| e.to_string())?;
    let _ = out.flush();
    Ok(status.as_u16())
}

fn replace_all(haystack: &[u8], needle: &[u8], with: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(haystack.len());
    let mut i = 0;
    while i < haystack.len() {
        if haystack[i..].starts_with(needle) {
            out.extend_from_slice(with);
            i += needle.len();
        } else {
            out.push(haystack[i]);
            i += 1;
        }
    }
    out
}

fn denied(host: &str) -> String {
    format!("{host} is not in this agent's allowed domains")
}

fn split_host_port(authority: &str, default: u16) -> (String, u16) {
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(']') || authority.starts_with('[') => {
            match port.parse() {
                Ok(p) => (host.trim_matches(['[', ']']).to_ascii_lowercase(), p),
                Err(_) => (authority.to_ascii_lowercase(), default),
            }
        }
        _ => (
            authority.trim_matches(['[', ']']).to_ascii_lowercase(),
            default,
        ),
    }
}

fn connect(host: &str, port: u16) -> std::io::Result<TcpStream> {
    let addr = (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| std::io::Error::other("no address"))?;
    TcpStream::connect_timeout(&addr, Duration::from_secs(15))
}

fn tunnel(
    client: TcpStream,
    mut client_out: TcpStream,
    upstream: TcpStream,
    pending: &[u8],
) -> std::io::Result<()> {
    let mut up_out = upstream.try_clone()?;
    up_out.write_all(pending)?;
    let mut client_in = client;
    client_in.set_read_timeout(None)?;
    let mut up_in = upstream;
    let a = thread::spawn(move || {
        let _ = std::io::copy(&mut client_in, &mut up_out);
        let _ = up_out.shutdown(Shutdown::Write);
    });
    let _ = std::io::copy(&mut up_in, &mut client_out);
    let _ = client_out.shutdown(Shutdown::Write);
    let _ = a.join();
    Ok(())
}

fn reply(out: &mut TcpStream, status: u16, message: &str) -> std::io::Result<()> {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        _ => "Bad Gateway",
    };
    let body = format!("habitat broker: {message}\n");
    write!(
        out,
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/plain\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )?;
    out.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upstream server that answers every request with what it received.
    fn echo_server() -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let got = String::from_utf8_lossy(&buf[..n]).to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{got}",
                    got.len()
                );
            }
        });
        port
    }

    fn ask(proxy: &Proxy, request: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        s.write_all(request.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    fn config(log: &std::path::Path) -> ProxyConfig {
        ProxyConfig {
            policy: EgressPolicy::allow(["127.0.0.1"]),
            secrets: vec![Secret {
                name: "token".into(),
                value: "s3cr3t-value".into(),
                domains: vec!["127.0.0.1".into()],
            }],
            log: Some(log.to_owned()),
            secret_scheme: "http",
        }
    }

    #[test]
    fn registry_preset_is_exact_and_connect_only() {
        let policy = EgressPolicy::package_registries();
        for host in [
            "PYPI.ORG",
            "files.pythonhosted.org",
            "registry.npmjs.org",
            "static.crates.io",
            "index.crates.io",
        ] {
            assert!(policy.permits(host));
        }
        assert!(!policy.permits("unknown.pypi.org"));
        let proxy = Proxy::start(ProxyConfig::new(policy)).unwrap();
        for request in [
            "CONNECT example.com:443",
            "CONNECT pypi.org:8080",
            "GET http://pypi.org/simple/",
        ] {
            let reply = ask(&proxy, &format!("{request} HTTP/1.1\r\n\r\n"));
            assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
        }
    }

    #[test]
    fn container_registry_preset_is_exact() {
        let policy = EgressPolicy::container_registries();
        for host in [
            "registry-1.docker.io",
            "AUTH.docker.io",
            "ghcr.io",
            "cdn03.quay.io",
        ] {
            assert!(policy.permits(host), "{host}");
        }
        for host in ["docker.io", "evil.ghcr.io", "pypi.org", "example.com"] {
            assert!(!policy.permits(host), "{host}");
        }
        let both = EgressPolicy::registries();
        assert!(both.permits("pypi.org") && both.permits("ghcr.io"));
        assert!(!both.permits("example.com") && !both.permits("evil.pypi.org"));
        let proxy = Proxy::start(ProxyConfig::new(policy)).unwrap();
        let reply = ask(&proxy, "GET http://ghcr.io/v2/ HTTP/1.1\r\n\r\n");
        assert!(reply.starts_with("HTTP/1.1 403"), "{reply}");
    }

    #[test]
    fn forwards_allowed_hosts_and_refuses_others() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("egress.jsonl");
        let proxy = Proxy::start(config(&log)).unwrap();
        let up = echo_server();
        let ok = ask(
            &proxy,
            &format!("GET http://127.0.0.1:{up}/hello HTTP/1.1\r\nHost: x\r\n\r\n"),
        );
        assert!(ok.starts_with("HTTP/1.1 200"), "{ok}");
        assert!(ok.contains("GET /hello"), "{ok}");

        let no = ask(&proxy, "GET http://example.com/ HTTP/1.1\r\n\r\n");
        assert!(no.starts_with("HTTP/1.1 403"), "{no}");
        assert!(no.contains("not in this agent's allowed domains"));
        let no = ask(&proxy, "CONNECT evil.test:443 HTTP/1.1\r\n\r\n");
        assert!(no.starts_with("HTTP/1.1 403"), "{no}");

        let lines = std::fs::read_to_string(&log).unwrap();
        assert_eq!(lines.lines().count(), 3);
        assert!(lines.contains("\"allowed\":false"));
    }

    #[test]
    fn secrets_are_filled_in_and_never_handed_back() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("egress.jsonl");
        let proxy = Proxy::start(config(&log)).unwrap();
        let up = echo_server();
        let out = ask(
            &proxy,
            &format!(
                "GET http://127.0.0.1:{up}/api HTTP/1.1\r\nAuthorization: Bearer {{{{secret:token}}}}\r\n\r\n"
            ),
        );
        assert!(out.starts_with("HTTP/1.1 200"), "{out}");
        // The upstream saw the value; the echo back is masked for the agent.
        assert!(out.contains("Bearer [secret:token]"), "{out}");
        assert!(!out.contains("s3cr3t-value"));
        let logged = std::fs::read_to_string(&log).unwrap();
        assert!(logged.contains("\"secrets\":[\"token\"]"));
        assert!(
            !logged.contains("s3cr3t-value"),
            "values never reach the log"
        );

        let unknown = ask(
            &proxy,
            &format!("GET http://127.0.0.1:{up}/ HTTP/1.1\r\nX: {{{{secret:other}}}}\r\n\r\n"),
        );
        assert!(unknown.contains("no secret `other`"), "{unknown}");
    }

    #[test]
    fn a_secret_stays_on_its_domains() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = config(&dir.path().join("e.jsonl"));
        cfg.policy = EgressPolicy::allow(["127.0.0.1", "localhost"]);
        cfg.secrets[0].domains = vec!["api.github.com".into()];
        let proxy = Proxy::start(cfg).unwrap();
        let up = echo_server();
        let out = ask(
            &proxy,
            &format!(
                "GET http://127.0.0.1:{up}/ HTTP/1.1\r\nAuthorization: {{{{secret:token}}}}\r\n\r\n"
            ),
        );
        assert!(out.contains("may not be sent to 127.0.0.1"), "{out}");
    }

    #[test]
    fn connect_relays_bytes_to_allowed_hosts() {
        let dir = tempfile::tempdir().unwrap();
        let proxy = Proxy::start(config(&dir.path().join("e.jsonl"))).unwrap();
        let up = echo_server();
        let mut s = TcpStream::connect(("127.0.0.1", proxy.port())).unwrap();
        write!(
            s,
            "CONNECT 127.0.0.1:{up} HTTP/1.1\r\n\r\nGET /through HTTP/1.1\r\n\r\n"
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        assert!(
            out.starts_with("HTTP/1.1 200 Connection established"),
            "{out}"
        );
        assert!(out.contains("GET /through"), "{out}");
    }
}
