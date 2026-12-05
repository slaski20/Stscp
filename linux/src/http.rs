// Copyright 2026 slaski20
// SPDX-License-Identifier: Apache-2.0

//! A minimal HTTP/1.1 client over GIO sockets (TLS for `https://`), so no HTTP crate is needed.
//! Used by the Claude API client and by the Ollama client. Every call blocks; the UI runs it on
//! a worker thread (see `background::blocking`).

use std::time::Duration;

use gtk::gio;
use gtk::gio::prelude::*;

/// Where requests go: `http://localhost:11434` or `https://api.anthropic.com`, with an
/// optional path prefix that request paths are appended to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub tls: bool,
    /// As written, brackets included for IPv6 literals (`[::1]`).
    pub host: String,
    pub port: u16,
    pub base_path: String,
}

impl Endpoint {
    pub fn parse(url: &str) -> Result<Self, String> {
        let url = url.trim();
        let invalid = || format!("“{url}” is not a valid http:// or https:// address.");
        let (tls, rest) = if let Some(rest) = url.strip_prefix("https://") {
            (true, rest)
        } else if let Some(rest) = url.strip_prefix("http://") {
            (false, rest)
        } else if !url.contains("://") && !url.is_empty() {
            (false, url)
        } else {
            return Err(invalid());
        };
        let (authority, path) = match rest.find('/') {
            Some(index) => (&rest[..index], rest[index..].trim_end_matches('/')),
            None => (rest, ""),
        };
        if authority.is_empty() || authority.contains('@') || authority.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(invalid());
        }
        let default_port = if tls { 443 } else { 80 };
        let (host, port) = if let Some(end) = authority.strip_prefix('[').and_then(|a| a.find(']')) {
            let host = &authority[..end + 2];
            match &authority[end + 2..] {
                "" => (host.to_string(), default_port),
                port => (host.to_string(), port.strip_prefix(':').and_then(|p| p.parse().ok()).ok_or_else(invalid)?),
            }
        } else {
            match authority.rsplit_once(':') {
                Some((host, port)) => (host.to_string(), port.parse().map_err(|_| invalid())?),
                None => (authority.to_string(), default_port),
            }
        };
        if host.is_empty() || port == 0 {
            return Err(invalid());
        }
        Ok(Self { tls, host, port, base_path: path.to_string() })
    }

    pub fn url(&self) -> String {
        format!("{}://{}:{}{}", if self.tls { "https" } else { "http" }, self.host, self.port, self.base_path)
    }
}

/// Sends one request and returns the status and body. `headers` must not contain CR or LF.
pub fn request(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let client = gio::SocketClient::new();
    client.set_tls(endpoint.tls);
    // Seconds; applies to connecting and to every read and write.
    client.set_timeout(timeout.as_secs().max(1) as u32);
    let connection = client
        .connect_to_host(&format!("{}:{}", endpoint.host, endpoint.port), endpoint.port, gio::Cancellable::NONE)
        .map_err(|e| e.message().to_string())?;
    let host_header = if (endpoint.tls && endpoint.port == 443) || (!endpoint.tls && endpoint.port == 80) {
        endpoint.host.clone()
    } else {
        format!("{}:{}", endpoint.host, endpoint.port)
    };
    let mut head = format!(
        "{method} {}{path} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: stscp/{}\r\nAccept: application/json\r\n\
         Connection: close\r\n",
        endpoint.base_path,
        env!("CARGO_PKG_VERSION"),
    );
    for (name, value) in headers {
        if value.contains(['\r', '\n']) || name.contains(['\r', '\n', ':']) {
            return Err("Invalid header value.".into());
        }
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(body) = body {
        head.push_str(&format!("Content-Type: application/json\r\nContent-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    let output = connection.output_stream();
    for part in [head.as_bytes(), body.unwrap_or_default()] {
        if part.is_empty() {
            continue;
        }
        match output.write_all(part, gio::Cancellable::NONE) {
            Ok((_, None)) => {}
            Ok((_, Some(error))) | Err(error) => return Err(error.message().to_string()),
        }
    }
    let input = connection.input_stream();
    let mut received = Vec::new();
    let mut buffer = vec![0u8; 65_536];
    loop {
        if let Some(response) = parse_response(&received)? {
            let _ = connection.close(gio::Cancellable::NONE);
            return Ok(response);
        }
        match input.read(&mut buffer[..], gio::Cancellable::NONE) {
            Ok(0) => break,
            Ok(count) => received.extend_from_slice(&buffer[..count]),
            // Servers often drop TLS without close_notify after a complete response.
            Err(error) => {
                return parse_response_at_eof(&received).ok_or_else(|| error.message().to_string());
            }
        }
    }
    parse_response_at_eof(&received).ok_or_else(|| "The connection closed before the response was complete.".into())
}

struct Head {
    status: u16,
    body_start: usize,
    content_length: Option<usize>,
    chunked: bool,
}

fn parse_head(data: &[u8]) -> Result<Option<Head>, String> {
    let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else { return Ok(None) };
    let text = String::from_utf8_lossy(&data[..end]);
    let mut lines = text.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("Unexpected HTTP response: {status_line}"))?;
    let mut head = Head { status, body_start: end + 4, content_length: None, chunked: false };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        if name == "content-length" {
            head.content_length = value.parse().ok();
        } else if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            head.chunked = true;
        }
    }
    Ok(Some(head))
}

/// Decodes a complete chunked body; `None` while chunks are still missing.
fn decode_chunked(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let line_end = data.windows(2).position(|w| w == b"\r\n")?;
        let size_text = String::from_utf8_lossy(&data[..line_end]);
        let size = usize::from_str_radix(size_text.split(';').next()?.trim(), 16).ok()?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Some(body);
        }
        if data.len() < size + 2 {
            return None;
        }
        body.extend_from_slice(&data[..size]);
        data = &data[size + 2..];
    }
}

/// A response is complete once its declared length (or final chunk) has arrived; informational
/// `1xx` responses are skipped.
fn parse_response(data: &[u8]) -> Result<Option<(u16, Vec<u8>)>, String> {
    let Some(head) = parse_head(data)? else { return Ok(None) };
    let rest = &data[head.body_start..];
    if (100..200).contains(&head.status) {
        return parse_response(rest);
    }
    if head.chunked {
        return Ok(decode_chunked(rest).map(|body| (head.status, body)));
    }
    match head.content_length {
        Some(length) if rest.len() >= length => Ok(Some((head.status, rest[..length].to_vec()))),
        _ => Ok(None),
    }
}

/// Without a length, the body runs until the connection closes.
fn parse_response_at_eof(data: &[u8]) -> Option<(u16, Vec<u8>)> {
    if let Ok(Some(response)) = parse_response(data) {
        return Some(response);
    }
    let head = parse_head(data).ok()??;
    if head.chunked || head.content_length.is_some() {
        return None;
    }
    Some((head.status, data[head.body_start..].to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_length_chunked_and_informational_responses() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";
        assert_eq!(parse_response(plain).unwrap(), Some((200, b"hello".to_vec())));
        assert_eq!(parse_response(&plain[..plain.len() - 1]).unwrap(), None);

        let chunked = b"HTTP/1.1 400 Bad\r\ntransfer-encoding: chunked\r\n\r\n4\r\nab\r\n\r\n3;x=y\r\ncde\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), Some((400, b"ab\r\ncde".to_vec())));
        assert_eq!(parse_response(&chunked[..30]).unwrap(), None);

        let continued = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 201 Created\r\nContent-Length: 2\r\n\r\nok";
        assert_eq!(parse_response(continued).unwrap(), Some((201, b"ok".to_vec())));

        let unbounded = b"HTTP/1.0 200 OK\r\n\r\nuntil close";
        assert_eq!(parse_response(unbounded).unwrap(), None);
        assert_eq!(parse_response_at_eof(unbounded), Some((200, b"until close".to_vec())));
        assert!(parse_response(b"garbage\r\n\r\n").is_err());
    }

    #[test]
    fn parses_endpoints() {
        let local = Endpoint::parse("http://localhost:11434/").unwrap();
        assert_eq!(local, Endpoint { tls: false, host: "localhost".into(), port: 11434, base_path: String::new() });
        assert_eq!(local.url(), "http://localhost:11434");
        assert_eq!(Endpoint::parse("localhost:11434").unwrap().port, 11434);
        let proxied = Endpoint::parse("https://gpu.example/ollama/").unwrap();
        assert_eq!((proxied.tls, proxied.port, proxied.base_path.as_str()), (true, 443, "/ollama"));
        let v6 = Endpoint::parse("http://[::1]:11434").unwrap();
        assert_eq!((v6.host.as_str(), v6.port), ("[::1]", 11434));
        for bad in ["", "ftp://x", "http://", "http://user@host", "http://host:port", "http://ho st", "http://h:0"] {
            assert!(Endpoint::parse(bad).is_err(), "{bad}");
        }
    }
}
