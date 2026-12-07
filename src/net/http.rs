//! HTTP/1.0 client (GET, POST and any other method) for `http://` and
//! `https://` (TLS 1.2 via tls.rs, certificates not verified). HTTP/1.0 + `Connection: close` keeps it simple: the server
//! ends the response by closing, and responses are never chunked in practice
//! (chunked bodies are still decoded if a server sends them anyway).

use super::{dns, tcp, tls};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const MAX_RESPONSE: usize = 4 * 1024 * 1024;
const IDLE_TICKS: u64 = 500;

pub struct Response {
    pub status: u16,
    /// Status line and headers, lines separated by "\r\n", without the blank line.
    pub head: String,
    pub body: Vec<u8>,
}

fn findBytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Value of header `name` (lower case, with colon) in a lower-cased header block.
fn headerValue<'a>(headLower: &'a str, name: &str) -> Option<&'a str> {
    headLower.lines().find_map(|l| l.strip_prefix(name).map(|v| v.trim()))
}

/// True once the response in `data` is complete (so we need not wait for the close).
fn complete(data: &[u8]) -> bool {
    let end = match findBytes(data, b"\r\n\r\n") {
        Some(e) => e,
        None => return false,
    };
    let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
    let body = data.len() - (end + 4);
    if let Some(len) = headerValue(&head, "content-length:").and_then(|v| v.parse::<usize>().ok()) {
        return body >= len;
    }
    if head.contains("transfer-encoding: chunked") {
        return data.ends_with(b"0\r\n\r\n");
    }
    false
}

fn decodeChunked(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(rel) = findBytes(&body[pos..], b"\r\n") {
        let line = String::from_utf8_lossy(&body[pos..pos + rel]).into_owned();
        let size = match usize::from_str_radix(line.split(';').next().unwrap_or("").trim(), 16) {
            Ok(s) => s,
            Err(_) => break,
        };
        pos += rel + 2;
        if size == 0 || pos + size > body.len() {
            if size != 0 {
                out.extend_from_slice(&body[pos..]); // truncated: keep what we have
            }
            break;
        }
        out.extend_from_slice(&body[pos..pos + size]);
        pos += size + 2; // skip the chunk's trailing CRLF
    }
    out
}

fn parseResponse(raw: &[u8]) -> Result<Response, String> {
    let end = findBytes(raw, b"\r\n\r\n").ok_or_else(|| String::from("malformed response (no header end)"))?;
    let head = String::from_utf8_lossy(&raw[..end]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| String::from("malformed status line"))?;
    let mut body = raw[end + 4..].to_vec();
    if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        body = decodeChunked(&body);
    }
    Ok(Response { status, head, body })
}

/// Performs one request. `headers` are "Name: value" lines; a POST body gets a
/// Content-Type of application/x-www-form-urlencoded unless one is given.
pub fn request(method: &str, url: &str, headers: &[String], body: &[u8]) -> Result<Response, String> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else {
        (false, url.strip_prefix("http://").unwrap_or(url))
    };
    let defaultPort = if secure { 443 } else { 80 };
    let (hostPort, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostPort.rfind(':') {
        Some(i) => (&hostPort[..i], hostPort[i + 1..].parse::<u16>().map_err(|_| String::from("invalid port"))?),
        None => (hostPort, defaultPort),
    };
    if host.is_empty() {
        return Err(String::from("missing host name"));
    }
    let ip = dns::resolve(host).map_err(String::from)?;
    tcp::connect(ip, port).map_err(String::from)?;
    let result = exchange(secure, method, host, (port, defaultPort), path, headers, body);
    tcp::close();
    result
}

/// The connection as the HTTP code sees it: raw TCP or TLS on top of it.
enum Link {
    Plain,
    Secure(tls::Session),
}

impl Link {
    fn send(&mut self, data: &[u8]) -> Result<(), String> {
        match self {
            Link::Plain => tcp::send(data).map_err(String::from),
            Link::Secure(s) => s.send(data),
        }
    }

    fn receive(&mut self, max: usize, idle: u64, complete: &dyn Fn(&[u8]) -> bool) -> Result<Vec<u8>, String> {
        match self {
            Link::Plain => tcp::receive(max, idle, complete).map_err(String::from),
            Link::Secure(s) => s.receive(max, idle, complete),
        }
    }
}

fn exchange(secure: bool, method: &str, host: &str, ports: (u16, u16), path: &str, headers: &[String], body: &[u8]) -> Result<Response, String> {
    let (port, defaultPort) = ports;
    let mut link = if secure { Link::Secure(tls::Session::connect(host)?) } else { Link::Plain };
    let result = transfer(&mut link, method, host, port == defaultPort, port, path, headers, body);
    if let Link::Secure(s) = &mut link {
        s.close();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn transfer(link: &mut Link, method: &str, host: &str, defaultPort: bool, port: u16, path: &str, headers: &[String], body: &[u8]) -> Result<Response, String> {
    let hostHeader = if defaultPort { String::from(host) } else { format!("{}:{}", host, port) };
    let mut req = format!("{} {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: RustOS\r\nAccept: */*\r\nConnection: close\r\n", method, path, hostHeader);
    for h in headers {
        req.push_str(h);
        req.push_str("\r\n");
    }
    let hasType = headers.iter().any(|h| h.to_ascii_lowercase().starts_with("content-type:"));
    if !body.is_empty() || method == "POST" {
        if !hasType {
            req.push_str("Content-Type: application/x-www-form-urlencoded\r\n");
        }
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("\r\n");
    let mut bytes = req.into_bytes();
    bytes.extend_from_slice(body);
    link.send(&bytes)?;
    let raw = link.receive(MAX_RESPONSE, IDLE_TICKS, &complete)?;
    parseResponse(&raw)
}
