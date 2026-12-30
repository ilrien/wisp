//! Route auth verifiers on `wisp serve` (`docs/design/route-auth-v0.md`).
//!
//! The seam sits before route dispatch: public routes stay public, every
//! other path asks the configured verifier, and any missing, malformed,
//! expired, or unverifiable credential is a `401`. With no `--auth` flag
//! the verifier is the existing loopback bearer token.
//!
//! Three additional shapes ship: `httpBasic` (env-named user/password,
//! constant-time compare), `issuer` (OIDC-style EdDSA JWT against a
//! static JWKS or pinned file, Ed25519 only via the in-tree `share`
//! crate), and `placeholder` (named but unconfigured: always rejects).
//! No hosted listener, cookie, OAuth flow, or key rotation ships here.

use crate::ssrf::{ParsedUrl, Resolver, SystemResolver};
use crate::web_http::{self, ExchangeRequest};
use provider::{parse_json, JVal};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_TOKEN_BYTES: usize = 8 * 1024;
const MAX_JWKS_BYTES: usize = 64 * 1024;
const MAX_JWKS_KEYS: usize = 16;
const MAX_KID_BYTES: usize = 128;
const JWT_SKEW_SECS: u64 = 60;
const JWKS_TIMEOUT: Duration = Duration::from_secs(5);
const JWKS_USER_AGENT: &str = "wisp-route-auth/0.1";

/// Raw CLI flag values for `--auth` selection. `resolve` turns them into
/// a concrete verifier or a startup error that never names a secret.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct AuthFlags {
    pub(crate) shape: Option<String>,
    pub(crate) user_env: Option<String>,
    pub(crate) password_env: Option<String>,
    pub(crate) issuer: Option<String>,
    pub(crate) audience: Option<String>,
    pub(crate) jwks: Option<String>,
}

/// A resolved verifier selection, before the loopback bearer token is
/// minted by the listener.
pub(crate) enum AuthSelection {
    Bearer,
    HttpBasic { user: Vec<u8>, password: Vec<u8> },
    Issuer(IssuerVerifier),
    Placeholder,
}

/// The request-time verifier held by the serve host.
pub(crate) enum RouteAuth {
    Bearer { token: String },
    HttpBasic { user: Vec<u8>, password: Vec<u8> },
    Issuer(IssuerVerifier),
    Placeholder,
}

pub(crate) struct JwtKey {
    kid: Option<String>,
    public: [u8; share::PUBLIC_LEN],
}

pub(crate) struct IssuerVerifier {
    issuer: String,
    audience: String,
    keys: Vec<JwtKey>,
}

impl AuthFlags {
    pub(crate) fn resolve(self) -> Result<AuthSelection, String> {
        let shape = self.shape.clone().unwrap_or_else(|| "bearer".to_string());
        match shape.as_str() {
            "bearer" => {
                reject_shape_flags(
                    &self,
                    shape.as_str(),
                    &[
                        ("--auth-user-env", self.user_env.is_some()),
                        ("--auth-password-env", self.password_env.is_some()),
                        ("--auth-issuer", self.issuer.is_some()),
                        ("--auth-audience", self.audience.is_some()),
                        ("--auth-jwks", self.jwks.is_some()),
                    ],
                )?;
                Ok(AuthSelection::Bearer)
            }
            "httpBasic" => {
                reject_shape_flags(
                    &self,
                    shape.as_str(),
                    &[
                        ("--auth-issuer", self.issuer.is_some()),
                        ("--auth-audience", self.audience.is_some()),
                        ("--auth-jwks", self.jwks.is_some()),
                    ],
                )?;
                let user_env = self
                    .user_env
                    .ok_or_else(|| "--auth httpBasic requires --auth-user-env <ENV>".to_string())?;
                let password_env = self.password_env.ok_or_else(|| {
                    "--auth httpBasic requires --auth-password-env <ENV>".to_string()
                })?;
                let user = read_env_secret("--auth-user-env", &user_env)?;
                let password = read_env_secret("--auth-password-env", &password_env)?;
                Ok(AuthSelection::HttpBasic { user, password })
            }
            "issuer" => {
                reject_shape_flags(
                    &self,
                    shape.as_str(),
                    &[
                        ("--auth-user-env", self.user_env.is_some()),
                        ("--auth-password-env", self.password_env.is_some()),
                    ],
                )?;
                let issuer = self
                    .issuer
                    .ok_or_else(|| "--auth issuer requires --auth-issuer <URL>".to_string())?;
                let audience = self
                    .audience
                    .ok_or_else(|| "--auth issuer requires --auth-audience <AUD>".to_string())?;
                if issuer.is_empty()
                    || issuer.len() > 512
                    || !issuer.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err("--auth-issuer must be a non-empty ASCII URL".to_string());
                }
                if audience.is_empty()
                    || audience.len() > 512
                    || !audience.bytes().all(|byte| byte.is_ascii_graphic())
                {
                    return Err("--auth-audience must be a non-empty ASCII string".to_string());
                }
                let source = match self.jwks {
                    Some(source) if !source.is_empty() => source,
                    _ => format!("{}/.well-known/jwks.json", issuer.trim_end_matches('/')),
                };
                let keys = load_jwks(&source)?;
                Ok(AuthSelection::Issuer(IssuerVerifier {
                    issuer,
                    audience,
                    keys,
                }))
            }
            "placeholder" => {
                reject_shape_flags(
                    &self,
                    shape.as_str(),
                    &[
                        ("--auth-user-env", self.user_env.is_some()),
                        ("--auth-password-env", self.password_env.is_some()),
                        ("--auth-issuer", self.issuer.is_some()),
                        ("--auth-audience", self.audience.is_some()),
                        ("--auth-jwks", self.jwks.is_some()),
                    ],
                )?;
                Ok(AuthSelection::Placeholder)
            }
            other => Err(format!(
                "unknown --auth shape {other:?}; expected bearer, httpBasic, issuer, or placeholder"
            )),
        }
    }
}

fn reject_shape_flags(
    _flags: &AuthFlags,
    shape: &str,
    present: &[(&str, bool)],
) -> Result<(), String> {
    for (flag, set) in present {
        if *set {
            return Err(format!("{flag} is not accepted with --auth {shape}"));
        }
    }
    Ok(())
}

impl RouteAuth {
    pub(crate) fn from_selection(selection: AuthSelection, token: String) -> Self {
        match selection {
            AuthSelection::Bearer => RouteAuth::Bearer { token },
            AuthSelection::HttpBasic { user, password } => RouteAuth::HttpBasic { user, password },
            AuthSelection::Issuer(verifier) => RouteAuth::Issuer(verifier),
            AuthSelection::Placeholder => RouteAuth::Placeholder,
        }
    }

    /// Fail-closed credential check. Errors, missing headers, malformed
    /// credentials, and wrong credentials all answer false.
    pub(crate) fn verify(&self, headers: &BTreeMap<String, String>, now_secs: u64) -> bool {
        match self {
            RouteAuth::Bearer { token } => match headers.get("authorization") {
                Some(value) => match value.strip_prefix("Bearer ") {
                    Some(presented) => constant_time_eq(presented.as_bytes(), token.as_bytes()),
                    None => false,
                },
                None => false,
            },
            RouteAuth::HttpBasic { user, password } => verify_http_basic(headers, user, password),
            RouteAuth::Issuer(verifier) => match headers.get("authorization") {
                Some(value) => match value.strip_prefix("Bearer ") {
                    Some(token) => verifier.verify(token, now_secs),
                    None => false,
                },
                None => false,
            },
            RouteAuth::Placeholder => false,
        }
    }

    pub(crate) fn challenge(&self) -> Option<&'static str> {
        match self {
            RouteAuth::Bearer { .. } | RouteAuth::Issuer(_) => Some("Bearer"),
            RouteAuth::HttpBasic { .. } => Some("Basic realm=\"wisp\""),
            RouteAuth::Placeholder => None,
        }
    }

    pub(crate) fn unauthorized_message(&self) -> &'static str {
        match self {
            RouteAuth::Bearer { .. } => "Missing or invalid bearer token",
            RouteAuth::HttpBasic { .. } | RouteAuth::Issuer(_) => "Missing or invalid credentials",
            RouteAuth::Placeholder => "Authentication is not configured",
        }
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    let mut diff = left.len() ^ right.len();
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= usize::from(*a ^ *b);
    }
    diff == 0
}

fn read_env_secret(flag: &str, name: &str) -> Result<Vec<u8>, String> {
    if name.is_empty() || name.len() > 128 || !name.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!("{flag} must name a non-empty environment variable"));
    }
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(value.into_bytes()),
        Ok(_) => Err(format!("{flag} environment variable {name} is empty")),
        Err(_) => Err(format!("{flag} environment variable {name} is not set")),
    }
}

fn verify_http_basic(headers: &BTreeMap<String, String>, user: &[u8], password: &[u8]) -> bool {
    let Some(value) = headers.get("authorization") else {
        return false;
    };
    let Some(encoded) = value.strip_prefix("Basic ") else {
        return false;
    };
    let Some(decoded) = corelib::envelope::b64_decode(encoded) else {
        return false;
    };
    let Some(separator) = decoded.iter().position(|byte| *byte == b':') else {
        return false;
    };
    let (presented_user, rest) = decoded.split_at(separator);
    let presented_password = &rest[1..];
    let user_ok = constant_time_eq(presented_user, user);
    let password_ok = constant_time_eq(presented_password, password);
    user_ok & password_ok
}

impl IssuerVerifier {
    fn verify(&self, token: &str, now_secs: u64) -> bool {
        if token.is_empty() || token.len() > MAX_TOKEN_BYTES {
            return false;
        }
        let segments: Vec<&str> = token.split('.').collect();
        let [header_segment, payload_segment, signature_segment] = segments.as_slice() else {
            return false;
        };
        let Some(header_bytes) = b64url_decode(header_segment) else {
            return false;
        };
        let Some(payload_bytes) = b64url_decode(payload_segment) else {
            return false;
        };
        let Some(signature) = b64url_decode(signature_segment) else {
            return false;
        };
        let Ok(header) = parse_json(&header_bytes) else {
            return false;
        };
        if !matches!(header, JVal::Obj(_)) {
            return false;
        }
        if header.get("alg").and_then(JVal::as_str) != Some("EdDSA") {
            return false;
        }
        if let Some(typ) = header.get("typ") {
            if typ.as_str() != Some("JWT") {
                return false;
            }
        }
        let presented_kid = match header.get("kid") {
            None => None,
            Some(value) => match value.as_str() {
                Some(kid) if !kid.is_empty() && kid.len() <= MAX_KID_BYTES => Some(kid),
                _ => return false,
            },
        };
        let signing_input = format!("{header_segment}.{payload_segment}");
        let candidates: Vec<&JwtKey> = match presented_kid {
            Some(kid) => self
                .keys
                .iter()
                .filter(|key| key.kid.as_deref() == Some(kid))
                .collect(),
            None => self.keys.iter().collect(),
        };
        if candidates.is_empty() {
            return false;
        }
        let verified = candidates
            .iter()
            .any(|key| share::verify_ed25519(&key.public, signing_input.as_bytes(), &signature));
        if !verified {
            return false;
        }
        let Ok(payload) = parse_json(&payload_bytes) else {
            return false;
        };
        if !matches!(payload, JVal::Obj(_)) {
            return false;
        }
        if payload.get("iss").and_then(JVal::as_str) != Some(self.issuer.as_str()) {
            return false;
        }
        let audience_ok = match payload.get("aud") {
            Some(JVal::Str(value)) => value == &self.audience,
            Some(JVal::Arr(items)) => items
                .iter()
                .any(|item| item.as_str() == Some(self.audience.as_str())),
            _ => false,
        };
        if !audience_ok {
            return false;
        }
        let Some(expires) = payload.get("exp").and_then(JVal::as_u64) else {
            return false;
        };
        if now_secs > expires.saturating_add(JWT_SKEW_SECS) {
            return false;
        }
        if let Some(not_before) = payload.get("nbf") {
            let Some(not_before) = not_before.as_u64() else {
                return false;
            };
            if now_secs.saturating_add(JWT_SKEW_SECS) < not_before {
                return false;
            }
        }
        true
    }
}

fn b64url_decode(segment: &str) -> Option<Vec<u8>> {
    if segment.is_empty() || segment.contains('=') {
        return None;
    }
    let remainder = segment.len() % 4;
    if remainder == 1 {
        return None;
    }
    let mut standard = String::with_capacity(segment.len() + 2);
    for ch in segment.chars() {
        standard.push(match ch {
            '-' => '+',
            '_' => '/',
            other => other,
        });
    }
    for _ in 0..((4 - remainder) % 4) {
        standard.push('=');
    }
    corelib::envelope::b64_decode(&standard)
}

fn load_jwks(source: &str) -> Result<Vec<JwtKey>, String> {
    let bytes = if source.starts_with("http://") || source.starts_with("https://") {
        fetch_jwks(source)?
    } else {
        let path = std::path::Path::new(source);
        let meta = std::fs::metadata(path)
            .map_err(|error| format!("cannot read JWKS file {source}: {error}"))?;
        if meta.len() > MAX_JWKS_BYTES as u64 {
            return Err(format!(
                "JWKS file {source} exceeds the {MAX_JWKS_BYTES}-byte limit"
            ));
        }
        std::fs::read(path).map_err(|error| format!("cannot read JWKS file {source}: {error}"))?
    };
    parse_jwks(&bytes)
}

fn fetch_jwks(url: &str) -> Result<Vec<u8>, String> {
    let parsed = ParsedUrl::parse(url).map_err(|error| format!("JWKS url: {error}"))?;
    let deadline = Instant::now() + JWKS_TIMEOUT;
    let addrs = if let Some(ip) = parsed.literal_ip() {
        vec![SocketAddr::new(ip, parsed.port)]
    } else {
        SystemResolver.resolve(&parsed.host, parsed.port, deadline)?
    };
    let host_header = parsed.host_header();
    let response = web_http::exchange(&ExchangeRequest {
        method: "GET",
        scheme: &parsed.scheme,
        tls_name: &parsed.host,
        host_header: &host_header,
        path: &parsed.path,
        user_agent: JWKS_USER_AGENT,
        addrs: &addrs,
        headers: &[],
        body: None,
        content_type: None,
        max_body: MAX_JWKS_BYTES,
        truncate_body: false,
        deadline,
    })
    .map_err(|error| format!("JWKS fetch from {url} failed: {error}"))?;
    if response.head.status != 200 {
        return Err(format!(
            "JWKS fetch from {url} returned HTTP {}",
            response.head.status
        ));
    }
    Ok(response.body)
}

fn parse_jwks(bytes: &[u8]) -> Result<Vec<JwtKey>, String> {
    if bytes.len() > MAX_JWKS_BYTES {
        return Err(format!("JWKS exceeds the {MAX_JWKS_BYTES}-byte limit"));
    }
    let doc = parse_json(bytes).map_err(|error| format!("JWKS is not JSON: {error}"))?;
    let Some(keys_val) = doc.get("keys") else {
        return Err("JWKS has no keys field".to_string());
    };
    let JVal::Arr(entries) = keys_val else {
        return Err("JWKS keys must be an array".to_string());
    };
    if entries.is_empty() || entries.len() > MAX_JWKS_KEYS {
        return Err(format!(
            "JWKS must carry 1..={MAX_JWKS_KEYS} keys, found {}",
            entries.len()
        ));
    }
    let mut keys = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        if !matches!(entry, JVal::Obj(_)) {
            return Err(format!("JWKS key {index} is not an object"));
        }
        if entry.get("kty").and_then(JVal::as_str) != Some("OKP")
            || entry.get("crv").and_then(JVal::as_str) != Some("Ed25519")
        {
            return Err(format!(
                "JWKS key {index} is not an Ed25519 OKP key; only EdDSA is supported"
            ));
        }
        if let Some(alg) = entry.get("alg") {
            if alg.as_str() != Some("EdDSA") {
                return Err(format!("JWKS key {index} alg is not EdDSA"));
            }
        }
        if let Some(use_val) = entry.get("use") {
            if use_val.as_str() != Some("sig") {
                return Err(format!("JWKS key {index} use is not sig"));
            }
        }
        let kid = match entry.get("kid") {
            None => None,
            Some(value) => match value.as_str() {
                Some(kid) if !kid.is_empty() && kid.len() <= MAX_KID_BYTES => {
                    if keys
                        .iter()
                        .any(|key: &JwtKey| key.kid.as_deref() == Some(kid))
                    {
                        return Err(format!("JWKS key {index} repeats kid {kid:?}"));
                    }
                    Some(kid.to_string())
                }
                _ => return Err(format!("JWKS key {index} has an invalid kid")),
            },
        };
        let Some(x) = entry.get("x").and_then(JVal::as_str) else {
            return Err(format!("JWKS key {index} has no x coordinate"));
        };
        let Some(raw) = b64url_decode(x) else {
            return Err(format!("JWKS key {index} x is not base64url"));
        };
        let Ok(public) = <[u8; share::PUBLIC_LEN]>::try_from(raw.as_slice()) else {
            return Err(format!(
                "JWKS key {index} x must be {} bytes",
                share::PUBLIC_LEN
            ));
        };
        keys.push(JwtKey { kid, public });
    }
    Ok(keys)
}
