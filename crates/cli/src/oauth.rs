//! OAuth device-authorization login (RFC 8628, the Codex-style
//! sign-in shape): the CLI prints a URL plus a user code, the user
//! authorizes in a browser, and the CLI polls the token endpoint
//! until the grant completes. Tokens land in `credentials.env`
//! through [`config::credentials::store_oauth`]; the refresh
//! piece here also revives expired grants for `auth check`,
//! `models`, and session discovery.
//!
//! Nothing here ever prints token material: the user code is
//! display-intended (the user must type it), while the device
//! code, access token, and refresh token only ever travel in
//! request bodies toward the two configured endpoints.

use std::path::Path;
use std::time::{Duration, Instant};

/// Device-flow parameters: the two endpoint URLs plus the public
/// client id come from flags (`--device-url`, `--token-url`,
/// `--client-id`) or the `WISP_OAUTH_*` environment fallbacks —
/// Wisp ships no built-in client, so there is no implicit
/// third party to leak a grant to.
#[derive(Debug, Clone)]
pub struct DeviceRequest {
    /// Normalized provider name the grant is stored under.
    pub provider: String,
    /// RFC 8628 device-authorization endpoint.
    pub device_url: String,
    /// Token endpoint (device poll + later refreshes).
    pub token_url: String,
    /// Public client id (not a secret).
    pub client_id: String,
    /// Space-separated scopes; empty omits the field.
    pub scope: String,
}

/// Public OAuth2 endpoints for a known vendor. Client id and
/// scope stay operator-supplied — Wisp ships no client, so a
/// preset alone can never complete a grant to an implicit third
/// party; it only saves pasting two stable public URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OAuthPreset {
    /// RFC 8628 device-authorization endpoint.
    pub device_url: &'static str,
    /// Token endpoint (device poll + refreshes).
    pub token_url: &'static str,
}

/// Endpoint preset by provider name (normalized both sides).
/// Today only Gemini/Google: Google's OAuth2 device endpoints
/// are long-stable public constants, pairing with a Google
/// Cloud OAuth client the operator creates (Gemini's OAuth
/// scope is not a documented constant, so no scope ships).
/// Anything else returns `None` — explicit `--device-url` /
/// `--token-url` (or `WISP_OAUTH_*` env) is then required.
pub fn preset_for_provider(name: &str) -> Option<OAuthPreset> {
    let flat: String = name
        .chars()
        .filter(|c| *c != '-' && *c != '_')
        .flat_map(|c| c.to_lowercase())
        .collect();
    match flat.as_str() {
        "gemini" | "google" => Some(OAuthPreset {
            device_url: "https://oauth2.googleapis.com/device/code",
            token_url: "https://oauth2.googleapis.com/token",
        }),
        _ => None,
    }
}

/// What a completed login (or refresh) stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrantSummary {
    /// Normalized provider name.
    pub provider: String,
    /// Access-token expiry, unix seconds (`0` = none stated).
    pub expires_at: u64,
    /// True when a refresh token was stored alongside.
    pub has_refresh: bool,
}

/// Server patience bounds: the device response's `expires_in` is
/// honored inside this clamp, and poll intervals stay inside
/// `[MIN_POLL_SECS, MAX_POLL_SECS]` (`slow_down` adds five).
const MIN_EXPIRES_SECS: u64 = 60;
const MAX_EXPIRES_SECS: u64 = 1800;
const MIN_POLL_SECS: u64 = 1;
const MAX_POLL_SECS: u64 = 60;
const SLOW_DOWN_STEP_SECS: u64 = 5;

/// `application/x-www-form-urlencoded` encoding: unreserved bytes
/// raw, space as `+`, everything else `%XX`.
pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn escape(text: &str, out: &mut String) {
        for byte in text.bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    out.push(byte as char);
                }
                b' ' => out.push('+'),
                other => {
                    out.push('%');
                    out.push(char::from_digit((other >> 4) as u32, 16).unwrap_or('0'));
                    out.push(char::from_digit((other & 15) as u32, 16).unwrap_or('0'));
                }
            }
        }
    }
    let mut out = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            out.push('&');
        }
        escape(name, &mut out);
        out.push('=');
        escape(value, &mut out);
    }
    out
}

fn str_field(doc: &provider::JVal, name: &str) -> Option<String> {
    doc.get(name)?.as_str().map(|text| text.to_string())
}

fn u64_field(doc: &provider::JVal, name: &str) -> Option<u64> {
    doc.get(name)?.as_u64()
}

/// Server error codes echo back into failures; keep only
/// token-safe characters so a hostile endpoint cannot smuggle
/// response bytes into Wisp's diagnostics.
fn sanitize_code(code: &str) -> String {
    let clean: String = code
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .collect();
    if clean.is_empty() {
        "unknown".to_string()
    } else {
        clean
    }
}

fn parse_json(body: &[u8], endpoint: &str) -> Result<provider::JVal, String> {
    provider::parse_json(body).map_err(|error| format!("{endpoint} returned non-JSON: {error}"))
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn clamp(value: u64, min: u64, max: u64) -> u64 {
    value.clamp(min, max)
}

fn http_error(endpoint: &str, status: u16, body: &[u8]) -> String {
    match parse_json(body, endpoint) {
        Ok(doc) => match str_field(&doc, "error") {
            Some(code) => format!(
                "{endpoint} failed: {} (status {status})",
                sanitize_code(&code)
            ),
            None => format!("{endpoint} failed: status {status}"),
        },
        Err(_) => format!("{endpoint} failed: status {status}"),
    }
}

/// Runs the device flow: requests codes, prints the user
/// instructions, polls until the user approves (or the grant
/// expires), and stores the resulting tokens. Blocks on poll
/// sleeps; the device response's `interval` sets the pace.
pub fn device_login(request: &DeviceRequest, creds_path: &Path) -> Result<GrantSummary, String> {
    let mut fields = vec![("client_id", request.client_id.as_str())];
    if !request.scope.trim().is_empty() {
        fields.push(("scope", request.scope.as_str()));
    }
    let response = provider::http_post_form(
        &request.device_url,
        &[],
        form_encode(&fields).as_bytes(),
        provider::MAX_HTTP_BODY_BYTES,
        provider::DEFAULT_CONNECT_TIMEOUT,
        provider::DEFAULT_IDLE_TIMEOUT,
    )
    .map_err(|error| format!("device endpoint unreachable: {error}"))?;
    if response.status != 200 {
        return Err(http_error(
            "device endpoint",
            response.status,
            &response.body,
        ));
    }
    let doc = parse_json(&response.body, "device endpoint")?;
    let device_code = str_field(&doc, "device_code")
        .filter(|code| !code.trim().is_empty())
        .ok_or_else(|| "device endpoint omitted device_code".to_string())?;
    let user_code = str_field(&doc, "user_code")
        .filter(|code| !code.trim().is_empty())
        .ok_or_else(|| "device endpoint omitted user_code".to_string())?;
    // `verification_uri_complete` embeds the code (one click);
    // otherwise the user types the code at `verification_uri`.
    let uri = str_field(&doc, "verification_uri_complete")
        .filter(|uri| !uri.trim().is_empty())
        .or_else(|| str_field(&doc, "verification_uri").filter(|uri| !uri.trim().is_empty()))
        .ok_or_else(|| "device endpoint omitted verification URI".to_string())?;
    let expires_in = u64_field(&doc, "expires_in")
        .map(|secs| clamp(secs, MIN_EXPIRES_SECS, MAX_EXPIRES_SECS))
        .unwrap_or(600);
    let mut interval = u64_field(&doc, "interval")
        .map(|secs| clamp(secs, MIN_POLL_SECS, MAX_POLL_SECS))
        .unwrap_or(5);
    // The user code is display-intended (the user types it into
    // the browser); the device code below travels only in poll
    // bodies and is never printed.
    println!("to log in as {}, visit:", request.provider);
    println!("  {uri}");
    println!("and enter code: {user_code}");
    println!("waiting for authorization ...");
    let deadline = Instant::now() + Duration::from_secs(expires_in);
    loop {
        if Instant::now() >= deadline {
            return Err("authorization timed out — run the login again".to_string());
        }
        std::thread::sleep(Duration::from_secs(interval));
        if Instant::now() >= deadline {
            return Err("authorization timed out — run the login again".to_string());
        }
        let poll = provider::http_post_form(
            &request.token_url,
            &[],
            form_encode(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code.as_str()),
                ("client_id", request.client_id.as_str()),
            ])
            .as_bytes(),
            provider::MAX_HTTP_BODY_BYTES,
            provider::DEFAULT_CONNECT_TIMEOUT,
            provider::DEFAULT_IDLE_TIMEOUT,
        )
        .map_err(|error| format!("token endpoint unreachable: {error}"))?;
        if poll.status == 200 {
            let grant = parse_json(&poll.body, "token endpoint")?;
            let access = str_field(&grant, "access_token")
                .filter(|token| !token.trim().is_empty())
                .ok_or_else(|| "token endpoint omitted access_token".to_string())?;
            let refresh = str_field(&grant, "refresh_token").unwrap_or_default();
            let expires_at = u64_field(&grant, "expires_in")
                .map(|secs| now_unix().saturating_add(secs))
                .unwrap_or(0);
            config::credentials::store_oauth(
                creds_path,
                &request.provider,
                &access,
                &refresh,
                expires_at,
                &request.token_url,
                &request.client_id,
            )
            .map_err(|error| format!("storing grant failed: {error}"))?;
            // The tokens are stored, never printed: the summary
            // carries only shape (expiry, refresh presence).
            return Ok(GrantSummary {
                provider: request.provider.clone(),
                expires_at,
                has_refresh: !refresh.trim().is_empty(),
            });
        }
        let error_doc = parse_json(&poll.body, "token endpoint").ok();
        let code = error_doc
            .as_ref()
            .and_then(|doc| str_field(doc, "error"))
            .unwrap_or_default();
        match code.as_str() {
            "authorization_pending" => {}
            "slow_down" => {
                interval = (interval + SLOW_DOWN_STEP_SECS).min(MAX_POLL_SECS);
            }
            _ => {
                return Err(http_error("token endpoint", poll.status, &poll.body));
            }
        }
    }
}

/// Refreshes an expired grant: posts the refresh token, stores
/// the new tokens (keeping the old refresh token when the server
/// answers without one — standard rotation practice), and
/// returns the stored shape.
pub fn refresh_grant(
    grant: &config::credentials::OAuthGrant,
    creds_path: &Path,
) -> Result<GrantSummary, String> {
    let response = provider::http_post_form(
        &grant.token_url,
        &[],
        form_encode(&[
            ("grant_type", "refresh_token"),
            ("refresh_token", grant.refresh_token.as_str()),
            ("client_id", grant.client_id.as_str()),
        ])
        .as_bytes(),
        provider::MAX_HTTP_BODY_BYTES,
        provider::DEFAULT_CONNECT_TIMEOUT,
        provider::DEFAULT_IDLE_TIMEOUT,
    )
    .map_err(|error| format!("token endpoint unreachable: {error}"))?;
    if response.status != 200 {
        return Err(http_error(
            "token endpoint",
            response.status,
            &response.body,
        ));
    }
    let doc = parse_json(&response.body, "token endpoint")?;
    let access = str_field(&doc, "access_token")
        .filter(|token| !token.trim().is_empty())
        .ok_or_else(|| "token endpoint omitted access_token".to_string())?;
    let refresh = str_field(&doc, "refresh_token")
        .filter(|token| !token.trim().is_empty())
        .unwrap_or_else(|| grant.refresh_token.clone());
    let expires_at = u64_field(&doc, "expires_in")
        .map(|secs| now_unix().saturating_add(secs))
        .unwrap_or(0);
    config::credentials::store_oauth(
        creds_path,
        &grant.provider,
        &access,
        &refresh,
        expires_at,
        &grant.token_url,
        &grant.client_id,
    )
    .map_err(|error| format!("storing refreshed grant failed: {error}"))?;
    Ok(GrantSummary {
        provider: grant.provider.clone(),
        expires_at,
        has_refresh: !refresh.trim().is_empty(),
    })
}

#[cfg(test)]
mod tests {
    use super::{form_encode, preset_for_provider};

    #[test]
    fn gemini_preset_points_at_google_endpoints() {
        let preset = preset_for_provider("gemini").expect("preset exists");
        assert_eq!(
            preset.device_url,
            "https://oauth2.googleapis.com/device/code"
        );
        assert_eq!(preset.token_url, "https://oauth2.googleapis.com/token");
        assert_eq!(preset_for_provider("Google"), Some(preset));
        // No client id or scope ships: the preset alone authorizes
        // nothing, so explicit endpoints stay required elsewhere.
        assert_eq!(preset_for_provider("openai"), None);
        assert_eq!(preset_for_provider(""), None);
    }

    #[test]
    fn form_encoding_covers_spaces_and_reserved_chars() {
        assert_eq!(
            form_encode(&[("scope", "read write"), ("id", "a:b/c")]),
            "scope=read+write&id=a%3ab%2fc"
        );
        assert_eq!(form_encode(&[]), "");
    }
}
