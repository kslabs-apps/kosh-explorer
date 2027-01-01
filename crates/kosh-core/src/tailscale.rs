//! Optional read-only Tailscale peer parser (`Spec 84`).
//!
//! Privacy guarantees:
//! - `#![forbid(unsafe_code)]`, zero external deps, zero subprocess calls here.
//! - [`TailscalePeer`] stores only a redacted IP label (`100.64.x.x` / `fd7a:…`) and implements
//!   a safe `Debug` representation so raw peer IPs are never logged.

use std::collections::BTreeMap;
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailscaleError {
    InvalidJson,
    Empty,
}

impl fmt::Display for TailscaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TailscaleError::InvalidJson => f.write_str("invalid tailscale status JSON"),
            TailscaleError::Empty => f.write_str("empty tailscale status output"),
        }
    }
}

/// Read-only view of a single Tailscale peer with its IP permanently redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct TailscalePeer {
    pub id: String,
    pub host_name: String,
    pub dns_name: String,
    pub os: String,
    pub online: bool,
    pub redacted_ip: Option<String>,
}

impl fmt::Debug for TailscalePeer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TailscalePeer")
            .field("id", &self.id)
            .field("host_name", &self.host_name)
            .field("os", &self.os)
            .field("online", &self.online)
            .field("redacted_ip", &"[redacted]")
            .finish()
    }
}

/// Redacts an IPv4 or IPv6 address so logs and UI never expose raw network addresses.
pub fn redact_ip(ip: &str) -> String {
    let trimmed = ip.trim();
    if let Some((a, rest)) = trimmed.split_once('.')
        && let Some((b, _)) = rest.split_once('.')
    {
        return format!("{a}.{b}.x.x");
    }
    if let Some((first, _)) = trimmed.split_once(':') {
        return format!("{first}:…");
    }
    "redacted".to_owned()
}

/// Parses `tailscale status --json` output into sorted peers (online first, then hostname).
pub fn parse_tailscale_status_json(raw: &str) -> Result<Vec<TailscalePeer>, TailscaleError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(TailscaleError::Empty);
    }
    let mut parser = JsonParser::new(trimmed);
    let root = parser.parse_value()?;
    let JsonValue::Object(map) = root else {
        return Err(TailscaleError::InvalidJson);
    };

    let mut peers = Vec::new();
    if let Some(JsonValue::Object(peer_map)) = map.get("Peer") {
        for (id, value) in peer_map {
            let JsonValue::Object(obj) = value else { continue };
            let host_name = obj_str(obj, "HostName").unwrap_or_default();
            let dns_name = obj_str(obj, "DNSName")
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_owned();
            let os = obj_str(obj, "OS").unwrap_or_default();
            let online = matches!(obj.get("Online"), Some(JsonValue::Bool(true)));
            let redacted_ip = obj
                .get("TailscaleIPs")
                .and_then(|v| match v {
                    JsonValue::Array(arr) => arr.first(),
                    _ => None,
                })
                .and_then(|v| match v {
                    JsonValue::String(s) if !s.is_empty() => Some(redact_ip(s)),
                    _ => None,
                });
            if host_name.is_empty() && dns_name.is_empty() {
                continue;
            }
            peers.push(TailscalePeer {
                id: id.clone(),
                host_name: if host_name.is_empty() {
                    dns_name.clone()
                } else {
                    host_name
                },
                dns_name,
                os,
                online,
                redacted_ip,
            });
        }
    }

    peers.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then_with(|| a.host_name.to_lowercase().cmp(&b.host_name.to_lowercase()))
    });
    Ok(peers)
}

fn obj_str(map: &BTreeMap<String, JsonValue>, key: &str) -> Option<String> {
    match map.get(key) {
        Some(JsonValue::String(s)) => Some(s.clone()),
        _ => None,
    }
}

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Number,
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self { bytes: input.as_bytes(), pos: 0, depth: 0 }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, TailscaleError> {
        self.depth += 1;
        if self.depth > 32 {
            return Err(TailscaleError::InvalidJson);
        }
        self.skip_ws();
        let val = match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonValue::String),
            Some(b't') => self.consume_lit(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.consume_lit(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.consume_lit(b"null", JsonValue::Null),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            _ => Err(TailscaleError::InvalidJson),
        };
        self.depth -= 1;
        val
    }

    fn consume_lit(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, TailscaleError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(TailscaleError::InvalidJson)
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, TailscaleError> {
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'e' | b'E') {
                self.pos += 1;
            } else {
                break;
            }
        }
        Ok(JsonValue::Number)
    }

    fn parse_string(&mut self) -> Result<String, TailscaleError> {
        if self.peek() != Some(b'"') {
            return Err(TailscaleError::InvalidJson);
        }
        self.pos += 1;
        let mut out = String::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.peek().ok_or(TailscaleError::InvalidJson)?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            if self.pos + 4 > self.bytes.len() {
                                return Err(TailscaleError::InvalidJson);
                            }
                            let hex = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
                                .map_err(|_| TailscaleError::InvalidJson)?;
                            let code = u32::from_str_radix(hex, 16)
                                .map_err(|_| TailscaleError::InvalidJson)?;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                            self.pos += 4;
                        }
                        _ => return Err(TailscaleError::InvalidJson),
                    }
                }
                _ => {
                    // Decode UTF-8 sequence starting at `self.pos - 1`.
                    let start = self.pos - 1;
                    let s = std::str::from_utf8(&self.bytes[start..])
                        .ok()
                        .and_then(|rest| rest.chars().next())
                        .or_else(|| {
                            let end = (start + 4).min(self.bytes.len());
                            std::str::from_utf8(&self.bytes[start..end])
                                .ok()
                                .and_then(|rest| rest.chars().next())
                        })
                        .ok_or(TailscaleError::InvalidJson)?;
                    out.push(s);
                    self.pos = start + s.len_utf8();
                }
            }
        }
        Err(TailscaleError::InvalidJson)
    }

    fn parse_array(&mut self) -> Result<JsonValue, TailscaleError> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(TailscaleError::InvalidJson),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, TailscaleError> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(TailscaleError::InvalidJson);
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                _ => return Err(TailscaleError::InvalidJson),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_peers_sorts_online_first_and_redacts_ips() {
        let sample = r#"{
            "Version": "1.78.0",
            "Self": { "HostName": "my-mac" },
            "Peer": {
                "nodekey:b": {
                    "HostName": "zeta-phone",
                    "DNSName": "zeta-phone.tail123.ts.net.",
                    "OS": "android",
                    "Online": false,
                    "TailscaleIPs": ["100.64.88.99"]
                },
                "nodekey:a": {
                    "HostName": "sumit-pc",
                    "DNSName": "sumit-pc.tail123.ts.net.",
                    "OS": "windows",
                    "Online": true,
                    "TailscaleIPs": ["100.64.12.34", "fd7a:115c:a1e0::1"]
                }
            }
        }"#;
        let peers = parse_tailscale_status_json(sample).unwrap();
        assert_eq!(peers.len(), 2);
        assert_eq!(peers[0].host_name, "sumit-pc");
        assert!(peers[0].online);
        assert_eq!(peers[0].redacted_ip.as_deref(), Some("100.64.x.x"));
        assert_eq!(peers[0].dns_name, "sumit-pc.tail123.ts.net");
        assert_eq!(peers[1].host_name, "zeta-phone");
        assert!(!peers[1].online);

        let dbg = format!("{:?}", peers[0]);
        assert!(!dbg.contains("100.64.12.34"));
        assert!(dbg.contains("[redacted]"));
        assert_eq!(redact_ip("fd7a:115c:a1e0::1"), "fd7a:…");
    }

    #[test]
    fn handles_empty_and_malformed_json() {
        assert_eq!(parse_tailscale_status_json(""), Err(TailscaleError::Empty));
        assert_eq!(parse_tailscale_status_json("{bad"), Err(TailscaleError::InvalidJson));
        assert!(parse_tailscale_status_json(r#"{"Peer":{}}"#).unwrap().is_empty());
    }
}
