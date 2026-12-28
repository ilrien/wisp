//! SSRF guard and seen-URL policy for the optional web built-ins
//! (`docs/design/web-tools-v0.md`).
//!
//! Pure URL parsing, address classification, a resolution seam, redirect
//! joining, and the seen-URL set. The guard protects `tool/web_fetch`'s
//! own requests only: it is defense-in-depth, not a sandbox, and every
//! other host tool keeps ambient user authority.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Instant;

/// Longest URL or redirect location the guard accepts.
pub(crate) const MAX_URL_BYTES: usize = 2048;
/// Default port for `http`.
pub(crate) const DEFAULT_HTTP_PORT: u16 = 80;
/// Default port for `https`.
pub(crate) const DEFAULT_HTTPS_PORT: u16 = 443;

/// One parsed absolute `http://` or `https://` URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedUrl {
    /// `http` or `https`.
    pub(crate) scheme: String,
    /// Lowercase bare host (no brackets); IPv6 literals are canonical.
    pub(crate) host: String,
    /// Host spelling for the `Host` header (bracketed IPv6).
    pub(crate) host_display: String,
    /// Explicit or default port.
    pub(crate) port: u16,
    /// Path plus query, always starting with `/`.
    pub(crate) path: String,
}

impl ParsedUrl {
    /// Parses and validates one URL under the web-tool allowlist: only
    /// lowercase `http://` and `https://`, visible ASCII only, no
    /// whitespace, control bytes, backslash, fragment, or userinfo, a
    /// DNS name, IPv4 literal, or bracketed IPv6 literal (no zone id),
    /// and a port in `1..=65535`.
    pub(crate) fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("url is empty".to_string());
        }
        if raw.len() > MAX_URL_BYTES {
            return Err(format!("url exceeds {MAX_URL_BYTES} bytes"));
        }
        if !raw.is_ascii() {
            return Err("url must be ASCII".to_string());
        }
        if raw
            .bytes()
            .any(|byte| !(0x21..=0x7e).contains(&byte) || byte == b'\\' || byte == b'#')
        {
            return Err(
                "url contains forbidden bytes (whitespace, control, backslash, or fragment)"
                    .to_string(),
            );
        }
        let (scheme, rest) = if let Some(rest) = raw.strip_prefix("http://") {
            ("http", rest)
        } else if let Some(rest) = raw.strip_prefix("https://") {
            ("https", rest)
        } else {
            return Err("url scheme must be http:// or https://".to_string());
        };
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..end];
        let remainder = &rest[end..];
        if authority.is_empty() {
            return Err("url has no host".to_string());
        }
        if authority.contains('@') {
            return Err("url must not carry userinfo".to_string());
        }
        let mut port_raw: Option<&str> = None;
        let host: String;
        let host_display: String;
        if let Some(after_bracket) = authority.strip_prefix('[') {
            let close = after_bracket
                .find(']')
                .ok_or_else(|| "url has an unterminated IPv6 literal".to_string())?;
            let inner = &after_bracket[..close];
            let tail = &after_bracket[close + 1..];
            if !tail.is_empty() {
                let port = tail
                    .strip_prefix(':')
                    .ok_or_else(|| "url has an invalid IPv6 authority".to_string())?;
                port_raw = Some(port);
            }
            if inner.contains('%') {
                return Err("url IPv6 literal must not carry a zone identifier".to_string());
            }
            let addr: Ipv6Addr = inner
                .parse()
                .map_err(|_| "url has an invalid IPv6 literal".to_string())?;
            host = addr.to_string();
            host_display = format!("[{host}]");
        } else {
            if authority.matches(':').count() > 1 {
                return Err("url has an unbracketed IPv6 literal".to_string());
            }
            let (name, port) = match authority.rsplit_once(':') {
                Some((name, port)) => (name, Some(port)),
                None => (authority, None),
            };
            if name.is_empty() {
                return Err("url has no host".to_string());
            }
            let lowered = name.to_ascii_lowercase();
            if let Ok(addr) = lowered.parse::<Ipv4Addr>() {
                host = addr.to_string();
                host_display = host.clone();
            } else {
                validate_hostname(&lowered)?;
                host = lowered;
                host_display = host.clone();
            }
            port_raw = port;
        }
        let port = match port_raw {
            None => {
                if scheme == "https" {
                    DEFAULT_HTTPS_PORT
                } else {
                    DEFAULT_HTTP_PORT
                }
            }
            Some(text) => {
                if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(format!("url has an invalid port {text:?}"));
                }
                let port: u16 = text
                    .parse()
                    .map_err(|_| format!("url has an invalid port {text:?}"))?;
                if port == 0 {
                    return Err("url port must be 1..=65535".to_string());
                }
                port
            }
        };
        let path = if remainder.is_empty() {
            "/".to_string()
        } else if remainder.starts_with('?') {
            format!("/{remainder}")
        } else {
            remainder.to_string()
        };
        Ok(Self {
            scheme: scheme.to_string(),
            host,
            host_display,
            port,
            path,
        })
    }

    /// The literal address when the host is an IPv4 or IPv6 literal.
    pub(crate) fn literal_ip(&self) -> Option<IpAddr> {
        self.host.parse().ok()
    }

    fn is_default_port(&self) -> bool {
        (self.scheme == "http" && self.port == DEFAULT_HTTP_PORT)
            || (self.scheme == "https" && self.port == DEFAULT_HTTPS_PORT)
    }

    /// The `Host` header value: bracketed IPv6, explicit non-default port.
    pub(crate) fn host_header(&self) -> String {
        if self.is_default_port() {
            self.host_display.clone()
        } else {
            format!("{}:{}", self.host_display, self.port)
        }
    }

    /// Canonical URL used for result fields and seen-URL comparison:
    /// lowercase scheme and host, default port removed, exact path/query.
    pub(crate) fn canonical(&self) -> String {
        if self.is_default_port() {
            format!("{}://{}{}", self.scheme, self.host_display, self.path)
        } else {
            format!(
                "{}://{}:{}{}",
                self.scheme, self.host_display, self.port, self.path
            )
        }
    }
}

fn validate_hostname(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 253 {
        return Err("url host is empty or exceeds 253 bytes".to_string());
    }
    if name.starts_with('.') || name.ends_with('.') || name.contains("..") {
        return Err(format!("url host {name:?} has an empty label"));
    }
    for label in name.split('.') {
        if label.is_empty() || label.len() > 63 {
            return Err(format!("url host {name:?} has an invalid label"));
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return Err(format!("url host {name:?} has a hyphen at a label edge"));
        }
        if !bytes
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-')
        {
            return Err(format!("url host {name:?} has an invalid character"));
        }
    }
    Ok(())
}

fn has_scheme(reference: &str) -> bool {
    let Some(colon) = reference.find(':') else {
        return false;
    };
    let prefix = &reference[..colon];
    if prefix.is_empty() || prefix.contains('/') || prefix.contains('?') {
        return false;
    }
    let mut chars = prefix.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() => {}
        _ => return false,
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.'))
}

fn normalize_path(raw: &str) -> String {
    let trailing = raw.ends_with('/');
    let mut segments: Vec<&str> = Vec::new();
    for segment in raw.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop();
            }
            other => segments.push(other),
        }
    }
    let mut out = if segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segments.join("/"))
    };
    if trailing && out != "/" {
        out.push('/');
    }
    out
}

/// Joins a redirect `Location` against the current URL: absolute,
/// scheme-relative, root-relative, relative, and query-only forms.
/// Fragments are stripped; dot segments are normalized; the result is
/// re-parsed under the same URL allowlist.
pub(crate) fn join_url(base: &ParsedUrl, location: &str) -> Result<ParsedUrl, String> {
    let trimmed = location.trim();
    if trimmed.is_empty() {
        return Err("redirect location is empty".to_string());
    }
    let without_fragment = trimmed.split('#').next().unwrap_or("");
    if without_fragment.is_empty() {
        return Err("redirect location is empty".to_string());
    }
    if without_fragment.len() > MAX_URL_BYTES {
        return Err(format!("redirect location exceeds {MAX_URL_BYTES} bytes"));
    }
    if has_scheme(without_fragment) {
        return ParsedUrl::parse(without_fragment);
    }
    if let Some(rest) = without_fragment.strip_prefix("//") {
        return ParsedUrl::parse(&format!("{}://{}", base.scheme, rest));
    }
    let (location_path, location_query) = match without_fragment.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (without_fragment, None),
    };
    let base_path = base
        .path
        .split_once('?')
        .map(|(path, _)| path)
        .unwrap_or(base.path.as_str());
    let joined_path = if location_path.is_empty() {
        base_path.to_string()
    } else if location_path.starts_with('/') {
        location_path.to_string()
    } else {
        let slash = base_path.rfind('/').map(|index| index + 1).unwrap_or(0);
        format!("{}{}", &base_path[..slash], location_path)
    };
    let path = normalize_path(&joined_path);
    let query = match location_query {
        Some(query) => format!("?{query}"),
        None if location_path.is_empty() => match base.path.split_once('?') {
            Some((_, query)) => format!("?{query}"),
            None => String::new(),
        },
        None => String::new(),
    };
    ParsedUrl::parse(&format!(
        "{}://{}:{}{}{}",
        base.scheme, base.host_display, base.port, path, query
    ))
}

/// Whether an address is public for the web-fetch guard. Any refused
/// range returns `false`: unspecified, loopback, private, CGNAT,
/// link-local, benchmarking, documentation, multicast, broadcast,
/// reserved, IPv4-mapped/compatible/NAT64/6to4/Teredo, unique-local,
/// site-local, or outside global unicast.
pub(crate) fn address_is_public(addr: IpAddr) -> bool {
    match addr {
        IpAddr::V4(ip) => ipv4_is_public(ip),
        IpAddr::V6(ip) => ipv6_is_public(ip),
    }
}

fn ipv4_is_public(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    let first = octets[0];
    let second = octets[1];
    !(first == 0
        || first == 10
        || (first == 100 && (64..=127).contains(&second))
        || first == 127
        || (first == 169 && second == 254)
        || (first == 172 && (16..=31).contains(&second))
        || (first == 192 && second == 0 && matches!(octets[2], 0 | 2))
        || (first == 192 && second == 88 && octets[2] == 99)
        || (first == 192 && second == 168)
        || (first == 198 && matches!(second, 18 | 19))
        || (first == 198 && second == 51 && octets[2] == 100)
        || (first == 203 && second == 0 && octets[2] == 113)
        || first >= 224)
}

fn ipv6_is_public(ip: Ipv6Addr) -> bool {
    if ip.to_ipv4().is_some() {
        return false;
    }
    let segments = ip.segments();
    let first = segments[0];
    if (first & 0xe000) != 0x2000 {
        return false;
    }
    if matches!(first, 0x2002 | 0x3ffe) {
        return false;
    }
    if first == 0x2001 {
        let second = segments[1];
        if second == 0x0000
            || second == 0x0db8
            || (second == 0x0002 && segments[2] == 0)
            || (second & 0xfff0) == 0x0010
            || (second & 0xfff0) == 0x0020
        {
            return false;
        }
    }
    true
}

/// Resolution seam for the guard. Production resolves through the OS;
/// tests inject a fixed table so no gate touches real DNS.
pub(crate) trait Resolver: std::fmt::Debug {
    fn resolve(&self, host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, String>;
}

/// The production resolver: system `ToSocketAddrs` with a bounded wait.
#[derive(Debug, Default)]
pub(crate) struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(&self, host: &str, port: u16, deadline: Instant) -> Result<Vec<SocketAddr>, String> {
        let host_owned = host.to_string();
        let (tx, rx) = std::sync::mpsc::sync_channel::<Result<Vec<SocketAddr>, String>>(1);
        std::thread::Builder::new()
            .name("wisp-web-resolve".to_string())
            .spawn(move || {
                let resolved = (host_owned.as_str(), port)
                    .to_socket_addrs()
                    .map(|addrs| addrs.collect::<Vec<_>>())
                    .map_err(|error| format!("cannot resolve {host_owned}:{port}: {error}"));
                let _ = tx.send(resolved);
            })
            .map_err(|error| format!("cannot start resolver: {error}"))?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err("request timed out".to_string());
        }
        match rx.recv_timeout(left) {
            Ok(result) => {
                let addrs = result?;
                if addrs.is_empty() {
                    Err(format!("{host}:{port} resolved no addresses"))
                } else {
                    Ok(addrs)
                }
            }
            Err(_) => Err("request timed out".to_string()),
        }
    }
}

/// Test-only resolver backed by a fixed host table.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct FixedResolver {
    pub(crate) hosts: std::collections::BTreeMap<String, Vec<IpAddr>>,
}

#[cfg(test)]
impl FixedResolver {
    pub(crate) fn new(pairs: &[(&str, &[&str])]) -> Self {
        let mut hosts = std::collections::BTreeMap::new();
        for (host, ips) in pairs {
            let parsed: Vec<IpAddr> = ips
                .iter()
                .map(|ip| ip.parse::<IpAddr>().expect("test IP literal"))
                .collect();
            hosts.insert((*host).to_string(), parsed);
        }
        Self { hosts }
    }
}

#[cfg(test)]
impl Resolver for FixedResolver {
    fn resolve(
        &self,
        host: &str,
        port: u16,
        _deadline: Instant,
    ) -> Result<Vec<SocketAddr>, String> {
        match self.hosts.get(host) {
            Some(ips) if !ips.is_empty() => {
                Ok(ips.iter().map(|ip| SocketAddr::new(*ip, port)).collect())
            }
            _ => Err(format!(
                "cannot resolve {host}:{port}: test resolver has no entry"
            )),
        }
    }
}

/// Address policy. Production is always `PublicOnly`; the loopback
/// allowance exists only in test builds so the success path can talk to
/// an offline loopback fixture server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddressPolicy {
    PublicOnly,
    #[cfg(test)]
    AllowLoopbackForTests,
}

/// A URL admitted by the guard plus the exact addresses to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Admitted {
    pub(crate) url: ParsedUrl,
    pub(crate) addrs: Vec<SocketAddr>,
}

/// URL admission guard: parses, resolves, and checks every address
/// before any socket is opened.
#[derive(Debug)]
pub(crate) struct SsrfGuard<'a> {
    resolver: &'a dyn Resolver,
    policy: AddressPolicy,
}

impl<'a> SsrfGuard<'a> {
    pub(crate) fn new(resolver: &'a dyn Resolver) -> Self {
        Self {
            resolver,
            policy: AddressPolicy::PublicOnly,
        }
    }

    #[cfg(test)]
    pub(crate) fn loopback_for_tests(resolver: &'a dyn Resolver) -> Self {
        Self {
            resolver,
            policy: AddressPolicy::AllowLoopbackForTests,
        }
    }

    /// Parses and admits one URL: literal IPs are checked directly;
    /// hostnames resolve once and every address is checked.
    #[cfg(test)]
    pub(crate) fn admit(&self, raw_url: &str, deadline: Instant) -> Result<Admitted, String> {
        let url = ParsedUrl::parse(raw_url)?;
        self.admit_parsed(&url, deadline)
    }

    /// Re-admits an already parsed URL (redirect hops). Every resolved
    /// address must pass the policy; one refused address refuses the
    /// whole host.
    pub(crate) fn admit_parsed(
        &self,
        url: &ParsedUrl,
        deadline: Instant,
    ) -> Result<Admitted, String> {
        if let Some(ip) = url.literal_ip() {
            self.check_ip(ip, &url.host)?;
            return Ok(Admitted {
                url: url.clone(),
                addrs: vec![SocketAddr::new(ip, url.port)],
            });
        }
        let resolved = self.resolver.resolve(&url.host, url.port, deadline)?;
        if resolved.is_empty() {
            return Err(format!("{}:{} resolved no addresses", url.host, url.port));
        }
        for addr in &resolved {
            self.check_ip(addr.ip(), &url.host)?;
        }
        Ok(Admitted {
            url: url.clone(),
            addrs: resolved,
        })
    }

    fn check_ip(&self, ip: IpAddr, host: &str) -> Result<(), String> {
        if ip_allowed(ip, self.policy) {
            Ok(())
        } else {
            Err(format!(
                "web_fetch refuses non-public address {ip} (host {host})"
            ))
        }
    }
}

fn ip_allowed(ip: IpAddr, policy: AddressPolicy) -> bool {
    match policy {
        AddressPolicy::PublicOnly => address_is_public(ip),
        #[cfg(test)]
        AddressPolicy::AllowLoopbackForTests => {
            if ip.is_loopback() {
                true
            } else {
                address_is_public(ip)
            }
        }
    }
}

/// Session seen-URL set for `web.url_policy = seen-only`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SeenUrls {
    urls: BTreeSet<String>,
}

impl SeenUrls {
    /// Records one canonical URL when it parses under the fetch
    /// allowlist.
    pub(crate) fn record_url(&mut self, raw: &str) {
        if let Ok(parsed) = ParsedUrl::parse(raw) {
            self.urls.insert(parsed.canonical());
        }
    }

    /// Records every `http://`/`https://` token in direct user text.
    pub(crate) fn record_text(&mut self, text: &str) {
        for raw in extract_urls(text) {
            self.record_url(&raw);
        }
    }

    /// Records URLs from direct user messages only (never tool output,
    /// assistant text, recalled memory, or framework context).
    pub(crate) fn record_messages(&mut self, messages: &[provider::ChatMessage]) {
        for message in messages {
            if message.role == provider::ChatRole::User {
                self.record_text(&message.content);
            }
        }
    }

    /// Whether the URL's canonical form was seen in this session.
    pub(crate) fn contains(&self, url: &ParsedUrl) -> bool {
        self.urls.contains(&url.canonical())
    }
}

/// Extracts bounded `http://`/`https://` tokens from one user message.
pub(crate) fn extract_urls(text: &str) -> Vec<String> {
    const MAX_SEEN_URLS: usize = 256;
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut cursor = 0;
    while cursor < bytes.len() && urls.len() < MAX_SEEN_URLS {
        let Some(start) = find_url_start(text, cursor) else {
            break;
        };
        let mut end = start;
        while end < bytes.len() {
            let byte = bytes[end];
            if byte <= b' '
                || matches!(
                    byte,
                    b'<' | b'>' | b'(' | b')' | b'[' | b']' | b'{' | b'}' | b'"' | b'\'' | b'`'
                )
            {
                break;
            }
            end += 1;
        }
        let mut token = &text[start..end];
        while token.len() > 1
            && matches!(
                token.as_bytes()[token.len() - 1],
                b'.' | b',' | b';' | b':' | b'!' | b'?'
            )
        {
            token = &token[..token.len() - 1];
        }
        if token.len() <= MAX_URL_BYTES && !token.is_empty() {
            urls.push(token.to_string());
        }
        cursor = end.max(start + 1);
    }
    urls
}

fn find_url_start(text: &str, from: usize) -> Option<usize> {
    let rest = text.get(from..)?;
    let http = rest.find("http://").map(|pos| from + pos);
    let https = rest.find("https://").map(|pos| from + pos);
    match (http, https) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (Some(a), None) | (None, Some(a)) => Some(a),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(role: provider::ChatRole, content: &str) -> provider::ChatMessage {
        provider::ChatMessage {
            role,
            content: content.to_string(),
            tool_call_id: None,
            tool_calls: Vec::new(),
            images: Vec::new(),
        }
    }

    #[test]
    fn url_parse_enforces_the_allowlist() {
        let parsed = ParsedUrl::parse("HTTPS://Example.com:443/A?b=1".into())
            .err()
            .expect("uppercase scheme refused");
        assert!(parsed.contains("scheme"), "{parsed}");
        for bad in [
            "",
            "file:///etc/passwd",
            "ftp://example.com/a",
            "gopher://example.com/",
            "data:text/plain,hi",
            "javascript:alert(1)",
            "http://user:pass@example.com/",
            "http://example.com/a#frag",
            "http://example.com/a b",
            "http://example.com\\a",
            "http://example.com:0/",
            "http://example.com:99999/",
            "http://example.com:/",
            "http://[::1",
            "http://[fe80::1%25eth0]/",
            "http://::1/",
            "http:///path",
            "http://.example.com/",
            "http://example..com/",
            "http://-example.com/",
            "http://example.com./",
            "http://exa_mple.com/",
        ] {
            assert!(
                ParsedUrl::parse(bad).is_err(),
                "{bad:?} must be refused by the URL allowlist"
            );
        }
        let long = format!("http://example.com/{}", "a".repeat(MAX_URL_BYTES));
        assert!(ParsedUrl::parse(&long).is_err());

        let ok = ParsedUrl::parse("http://Example.COM:8080/a/b?q=1").expect("parses");
        assert_eq!(ok.host, "example.com");
        assert_eq!(ok.host_header(), "example.com:8080");
        assert_eq!(ok.canonical(), "http://example.com:8080/a/b?q=1");
        let default_port = ParsedUrl::parse("https://example.com:443").expect("parses");
        assert_eq!(default_port.path, "/");
        assert_eq!(default_port.canonical(), "https://example.com/");
        assert_eq!(default_port.host_header(), "example.com");
        let query_only = ParsedUrl::parse("http://example.com?x=1").expect("parses");
        assert_eq!(query_only.path, "/?x=1");
        let v6 = ParsedUrl::parse("https://[0:0::1]:8443/x").expect("parses");
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.host_header(), "[::1]:8443");
        assert_eq!(
            v6.canonical(),
            "https://[::1]:8443/x",
            "IPv6 literals canonicalize"
        );
    }

    #[test]
    fn address_policy_refuses_non_public_ranges() {
        for refused in [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "127.255.255.254",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.10",
            "192.0.2.1",
            "192.88.99.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "239.255.255.255",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::ffff:127.0.0.1",
            "::ffff:8.8.8.8",
            "::ffff:0:0",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "100::1",
            "64:ff9b::7f00:1",
            "2001::1",
            "2001:2::1",
            "2001:10::1",
            "2001:20::1",
            "2001:db8::1",
            "2002:c000:204::1",
            "3ffe::1",
        ] {
            let addr: IpAddr = refused.parse().expect("ip");
            assert!(
                !address_is_public(addr),
                "{refused} must be refused by the address policy"
            );
        }
        for public in [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "198.17.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
        ] {
            let addr: IpAddr = public.parse().expect("ip");
            assert!(
                address_is_public(addr),
                "{public} must be public for the guard"
            );
        }
    }

    #[test]
    fn guard_checks_literals_and_every_resolved_address() {
        let resolver = FixedResolver::new(&[
            (
                "docs.example",
                &["93.184.216.34", "2606:2800:220:1:248:1893:25c8:1946"],
            ),
            ("mixed.example", &["93.184.216.34", "127.0.0.1"]),
            ("local.example", &["127.0.0.1", "::1"]),
            ("metadata.example", &["169.254.169.254"]),
        ]);
        let guard = SsrfGuard::new(&resolver);
        let deadline = Instant::now() + std::time::Duration::from_secs(5);

        for (raw, needle) in [
            ("http://127.0.0.1/", "non-public address 127.0.0.1"),
            ("http://10.0.0.1/", "non-public address 10.0.0.1"),
            (
                "http://169.254.169.254/latest/meta-data",
                "non-public address 169.254.169.254",
            ),
            ("http://[::1]/", "non-public address ::1"),
            (
                "http://[::ffff:127.0.0.1]/",
                "non-public address ::ffff:7f00:1",
            ),
            ("http://local.example/", "non-public address 127.0.0.1"),
            ("http://mixed.example/", "non-public address 127.0.0.1"),
            (
                "http://metadata.example/",
                "non-public address 169.254.169.254",
            ),
        ] {
            let error = guard.admit(raw, deadline).expect_err("guard refuses");
            assert!(error.contains(needle), "{raw}: {error}");
        }

        let admitted = guard
            .admit("https://docs.example/page", deadline)
            .expect("public host admitted");
        assert_eq!(admitted.addrs.len(), 2);
        assert_eq!(admitted.url.host, "docs.example");
        assert_eq!(admitted.url.port, 443);

        let unresolved = guard
            .admit("http://missing.example/", deadline)
            .expect_err("unresolved host refuses");
        assert!(unresolved.contains("cannot resolve"), "{unresolved}");

        let test_guard = SsrfGuard::loopback_for_tests(&resolver);
        let loopback = test_guard
            .admit("http://127.0.0.1:8080/x", deadline)
            .expect("test loopback policy admits loopback");
        assert_eq!(loopback.addrs[0].port(), 8080);
        assert!(
            test_guard.admit("http://10.0.0.1/", deadline).is_err(),
            "the test loopback policy still refuses private addresses"
        );
    }

    #[test]
    fn redirect_locations_join_and_reparse() {
        let base = ParsedUrl::parse("https://example.com/a/b?old=1").expect("base");
        assert_eq!(
            join_url(&base, "https://other.example/x?y=2#frag")
                .expect("absolute")
                .canonical(),
            "https://other.example/x?y=2"
        );
        assert_eq!(
            join_url(&base, "//cdn.example/p")
                .expect("scheme-relative")
                .canonical(),
            "https://cdn.example/p"
        );
        assert_eq!(
            join_url(&base, "/root/path")
                .expect("root-relative")
                .canonical(),
            "https://example.com/root/path"
        );
        assert_eq!(
            join_url(&base, "sibling").expect("relative").canonical(),
            "https://example.com/a/sibling"
        );
        assert_eq!(
            join_url(&base, "../up?q=1")
                .expect("dot segments")
                .canonical(),
            "https://example.com/up?q=1"
        );
        assert_eq!(
            join_url(&base, "?fresh=2").expect("query-only").canonical(),
            "https://example.com/a/b?fresh=2"
        );
        assert_eq!(
            join_url(&base, "sub/").expect("trailing slash").canonical(),
            "https://example.com/a/sub/"
        );
        assert!(join_url(&base, "file:///etc/passwd").is_err());
        assert!(
            join_url(&base, "http://127.0.0.1/").is_ok(),
            "guard admits later"
        );
        assert!(join_url(&base, "  ").is_err());
        assert!(join_url(&base, "#only").is_err());
    }

    #[test]
    fn seen_urls_match_canonical_user_tokens_and_search_results() {
        let mut seen = SeenUrls::default();
        seen.record_text(
            "Read https://Example.com:443/docs?x=1, then (http://other.example/a). Ignore https://unused.example/",
        );
        seen.record_url("http://other.example/a");
        let target = ParsedUrl::parse("https://example.com/docs?x=1#ignored").expect("parse");
        assert_eq!(target.canonical(), "https://example.com/docs?x=1");
        assert!(seen.contains(&ParsedUrl::parse("https://example.com/docs?x=1").expect("parse")));
        assert!(!seen.contains(&ParsedUrl::parse("https://example.com/docs?x=2").expect("parse")));
        assert!(seen.contains(&ParsedUrl::parse("http://other.example/a").expect("parse")));
        assert!(!seen.contains(&ParsedUrl::parse("http://other.example/b").expect("parse")));

        let messages = vec![
            message(provider::ChatRole::User, "see https://user.example/page"),
            message(
                provider::ChatRole::Assistant,
                "see https://model.example/page",
            ),
            message(provider::ChatRole::Tool, "see https://tool.example/page"),
        ];
        let mut from_messages = SeenUrls::default();
        from_messages.record_messages(&messages);
        assert!(from_messages.contains(&ParsedUrl::parse("https://user.example/page").expect("p")));
        assert!(
            !from_messages.contains(&ParsedUrl::parse("https://model.example/page").expect("p"))
        );
        assert!(!from_messages.contains(&ParsedUrl::parse("https://tool.example/page").expect("p")));

        assert_eq!(
            extract_urls("a http://one.example/x b https://two.example/y."),
            vec![
                "http://one.example/x".to_string(),
                "https://two.example/y".to_string()
            ]
        );
    }
}
