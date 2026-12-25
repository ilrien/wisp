//! Streaming adapter over std TCP (+ vendored rustls for `https://`).
//!
//! One transport serves the whole provider matrix (`crate::shapes`):
//! per-shape auth headers, chat paths/bodies, models documents, and
//! SSE line/terminal semantics over a shared socket+framing core.
//! v0 tests run fully offline against loopback mocks (plain and
//! TLS with a checked-in test root).

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::provider::{
    CancelFlag, ChatRequest, Chunk, FinishReason, ProviderConfig, ProviderError, ProviderEvent,
    DEFAULT_POLL_INTERVAL, MAX_IDLE_TIMEOUT,
};
use crate::redact::{token_clean, token_clean_with_key};
use crate::shapes::{ApiShape, SseStreamState};
use crate::{parse_json, JVal};

/// Total response body ceiling (headers excluded).
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;
/// One SSE line ceiling (the `[DONE]` marker excluded from spirit
/// but not from the check — anything that long is corrupt).
pub const MAX_LINE_BYTES: usize = 64 << 10;
/// Response header block ceiling.
pub const MAX_HEADER_BYTES: usize = 16 << 10;
/// Non-2xx body head kept for diagnostics.
pub const MAX_STATUS_BODY_HEAD: usize = 2048;
/// `GET /models` body ceiling: large gateways (OpenRouter, Vercel AI Gateway) return ~500 KB catalogs.
pub const MAX_MODELS_BODY_BYTES: usize = 4 << 20;
/// Cap on listed model ids, shared with the shape parsers and the
/// pricing overlay (canonical definition in `crate::provider`).
pub use crate::provider::MAX_MODELS_LISTED;

/// One catalog entry from `GET {base}/models`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    /// Opaque model id, e.g. `gpt-4o-mini`.
    pub id: String,
}

/// Parses an OpenAI-style models document (`{"data": [{"id": …}]}`)
/// into ids. Kept as the compatibility entry point; the matrix
/// parses through [`ApiShape::parse_models`].
pub fn parse_models(body: &[u8]) -> Result<Vec<ModelInfo>, ProviderError> {
    ApiShape::OpenAi.parse_models(body)
}

/// Parsed `http(s)://host[:port][/prefix]` target.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    host: String,
    port: u16,
    prefix: String,
    /// True for `https://`: the socket is upgraded with rustls.
    tls: bool,
}

fn parse_target(base_url: &str) -> Result<Target, ProviderError> {
    let (rest, tls) = match base_url.strip_prefix("http://") {
        Some(rest) => (rest, false),
        None => match base_url.strip_prefix("https://") {
            Some(rest) => (rest, true),
            None => {
                return Err(ProviderError::Transport(format!(
                    "base URL must start with http:// or https://, got {base_url:?}"
                )));
            }
        },
    };
    if rest.is_empty() {
        return Err(ProviderError::Transport(
            "empty http:// base URL".to_string(),
        ));
    }
    let (authority, prefix) = match rest.find('/') {
        // Trailing slashes are stripped so `{prefix}/models` never
        // doubles into `//models` for slash-terminated base URLs.
        Some(i) => (&rest[..i], rest[i..].trim_end_matches('/').to_string()),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(ProviderError::Transport("missing host".to_string()));
    }
    // The authority and prefix are written into the request head
    // (`Host:` and the request line), so either must never carry
    // whitespace, controls, or URL metacharacters that would end
    // the header or start a query/fragment. Userinfo (`@`) is
    // refused rather than interpreted, since v0 has no credential
    // surface for it.
    if rest.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return Err(ProviderError::Transport(
            "base URL must not contain whitespace or control characters".to_string(),
        ));
    }
    if authority.contains(['@', '?', '#', '[', ']']) {
        return Err(ProviderError::Transport(format!(
            "base URL authority is not a plain host: {authority:?}"
        )));
    }
    if prefix.contains(['?', '#', '\\']) {
        return Err(ProviderError::Transport(format!(
            "base URL path must not contain ?, #, or backslashes: {prefix:?}"
        )));
    }
    // Last colon splits host/port; a bare host defaults to 80.
    // IPv6 literals are out of scope for v0 (loopback tests use
    // 127.0.0.1) and refused loudly rather than misparsed.
    if authority.starts_with('[') {
        return Err(ProviderError::Transport(
            "IPv6 literals are unsupported in v0".to_string(),
        ));
    }
    let (host, port) = match authority.rfind(':') {
        Some(i) => {
            let port: u16 = authority[i + 1..]
                .parse()
                .map_err(|_| ProviderError::Transport(format!("bad port in {authority:?}")))?;
            (&authority[..i], port)
        }
        // Scheme defaults: 80 for plain, 443 for TLS.
        None => (authority, if tls { 443 } else { 80 }),
    };
    if host.is_empty() {
        return Err(ProviderError::Transport("missing host".to_string()));
    }
    // The host goes into the `Host:` header verbatim. Restrict it
    // to the plain host-name alphabet: letters, digits, hyphen,
    // dot, and underscore (kept for local aliases). No percent,
    // colon, or bracket can reach the header, and a userinfo `@`
    // was already refused above.
    if !host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(ProviderError::Transport(format!(
            "base URL host is not a plain host name: {host:?}"
        )));
    }
    Ok(Target {
        host: host.to_string(),
        port,
        prefix,
        tls,
    })
}

fn transport(detail: &str) -> ProviderError {
    ProviderError::Transport(token_clean(detail, 200))
}

/// A read that found nothing within the poll interval: the peer is
/// slow, not gone.
///
/// This is the poll's own signal, not a failure: the read checks the
/// cancel flag and the idle deadline and then hands the turn back.
fn is_stall(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
    )
}

fn io_error(error: std::io::Error) -> ProviderError {
    if error.kind() == std::io::ErrorKind::TimedOut {
        ProviderError::Timeout
    } else {
        transport(&error.to_string())
    }
}

fn tls_error(error: impl std::fmt::Display) -> ProviderError {
    transport(&error.to_string())
}

/// Connected socket: plain TCP, or TCP upgraded with rustls.
/// Both halves implement `Read`+`Write`, so the framing core
/// above never knows which one it reads.
enum Stream {
    Plain(TcpStream),
    // Boxed: the TLS session state is ~1 KiB; boxing keeps `Conn`
    // small while the `Read`+`Write` impls stay uniform.
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.read(buf),
            Stream::Tls(stream) => stream.read(buf),
        }
    }
}

impl Stream {
    /// Re-arms the socket's read timeout.
    ///
    /// The timeout is what turns a blocking read into a poll: the
    /// streaming path arms the short poll interval, so a read that
    /// finds nothing hands control back instead of waiting out the
    /// whole idle deadline. The TLS half owns its socket, so the
    /// timeout is armed on that socket.
    fn set_read_timeout(&mut self, timeout: Option<Duration>) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.set_read_timeout(timeout),
            Stream::Tls(stream) => stream.sock.set_read_timeout(timeout),
        }
    }

    /// Arms the short poll interval on the socket.
    ///
    /// From here on a read that finds nothing within the interval
    /// hands control back to the caller. The idle deadline is not the
    /// socket's business any more: the connection measures it from
    /// the last byte received, so a provider that keeps talking never
    /// trips it and one that goes quiet trips it exactly as before.
    fn arm_poll(&mut self) -> Result<(), ProviderError> {
        self.set_read_timeout(Some(DEFAULT_POLL_INTERVAL))
            .map_err(io_error)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Plain(stream) => stream.write(buf),
            Stream::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Plain(stream) => stream.flush(),
            Stream::Tls(stream) => stream.flush(),
        }
    }
}

/// Trust roots: the Mozilla bundle plus operator/test extras from
/// `WISP_TLS_EXTRA_ROOTS` (a PEM file path; missing or unparsable
/// entries are ignored so one bad cert never kills the bundle).
fn tls_roots() -> rustls::RootCertStore {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Ok(path) = std::env::var("WISP_TLS_EXTRA_ROOTS") {
        if let Ok(bytes) = std::fs::read(&path) {
            let mut cursor = std::io::Cursor::new(bytes);
            while let Ok(Some(der)) = rustls_pemfile::read_one(&mut cursor) {
                if let rustls_pemfile::Item::X509Certificate(der) = der {
                    let _ = roots.add(der);
                }
            }
        }
    }
    roots
}

/// Upgrades a connected TCP socket to TLS for `host` (SNI +
/// hostname/IP verification via rustls; DNS names and IP SANs
/// both verify — loopback fixtures use an IP-SAN test cert).
///
/// The handshake is completed here, while the socket still carries
/// the connect deadline. A handshake needs more than one round trip,
/// and the short poll interval the streaming path arms afterwards
/// would cut it short — a provider that answers the first flight a
/// little late would look like a peer that had gone quiet.
fn tls_upgrade(
    mut stream: TcpStream,
    host: &str,
) -> Result<Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>, ProviderError> {
    let config = rustls::ClientConfig::builder()
        .with_root_certificates(tls_roots())
        .with_no_client_auth();
    let name: rustls::pki_types::ServerName = host
        .to_owned()
        .try_into()
        .map_err(|_| ProviderError::Transport(format!("bad TLS host: {host:?}")))?;
    let mut connection =
        rustls::ClientConnection::new(std::sync::Arc::new(config), name).map_err(tls_error)?;
    connection.complete_io(&mut stream).map_err(tls_error)?;
    Ok(Box::new(rustls::StreamOwned::new(connection, stream)))
}

/// Credential provenance attached to an adapter for route-aware
/// callers such as strict paid reservations. Adapters built directly
/// by fixtures and callers default to `Unspecified`, which strict paid
/// admission refuses rather than assumes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CredentialKind {
    /// The caller did not record credential provenance.
    #[default]
    Unspecified,
    /// A static API key from Wisp's credential file or process env.
    ApiKey,
    /// An OAuth access token (a grant/quota credential, not a
    /// per-token API-key route).
    OAuth,
    /// Key material borrowed read-only from another harness.
    External,
    /// No credential: a keyless local endpoint.
    Keyless,
}

/// Adapter bound to one `http(s)://` endpoint, model, credential,
/// and wire shape. `Debug` redacts the key by construction.
#[derive(Clone)]
pub struct OpenAiAdapter {
    target: Target,
    api_key: String,
    model: String,
    shape: ApiShape,
    credential: CredentialKind,
    connect_timeout: Duration,
    idle_timeout: Duration,
}

/// A read failure under a set cancel flag is a cancel. Cancel wins all
/// ties, so an operator who stopped a turn is never told the provider
/// failed on the very read the stop was waiting for.
fn cancel_wins(error: ProviderError, cancel: &CancelFlag) -> ProviderError {
    if cancel.is_cancelled() {
        ProviderError::Cancelled
    } else {
        error
    }
}

/// Marker-less close with content already delivered (e.g. a
/// provider that finishes a turn by closing the stream after the
/// last delta without emitting an explicit `finish_reason` or
/// terminal marker): synthesize `Stop` so the call returns
/// cleanly. Truly empty streams (no deltas, no finish) still
/// error as truncated.
///
/// A close whose streamed tool calls are all complete
/// (`calls_complete`) synthesizes `ToolCalls` instead: the call
/// arrived whole, only the finish marker is missing. A close with
/// an incomplete call (arguments cut mid-flight) is truncation,
/// not a finish — the retry contract discards partial state and
/// a second attempt wins (`retry_discards_partial_tool_state`).
fn synthesize_marker_less_close(
    finish: Option<FinishReason>,
    delivered: bool,
    tool_calls_complete: bool,
    marker_less_shape: bool,
) -> Result<FinishReason, ProviderError> {
    if let Some(reason) = finish {
        return Ok(reason);
    }
    if tool_calls_complete {
        return Ok(FinishReason::ToolCalls);
    }
    if !marker_less_shape && delivered {
        return Ok(FinishReason::Stop);
    }
    Err(transport("truncated stream"))
}

/// Resolve a target's host inside `deadline`.
///
/// `to_socket_addrs` blocks in the system resolver with no way to bound
/// it, so an operator-configured base URL whose nameserver is slow or
/// unreachable hung the single-threaded host past every declared
/// deadline. The resolution runs on its own thread and the caller waits
/// with a timeout, which is the same bounded-wait shape
/// `supervise::write_request` uses for a blocked pipe write. A
/// resolution that outlives the deadline leaks one thread that finishes
/// on its own; the host thread never waits for it.
fn resolve_within(
    host: &str,
    port: u16,
    deadline: Duration,
) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
    let host = host.to_string();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("wisp-resolver".to_string())
        .spawn(move || {
            let resolved = (host.as_str(), port)
                .to_socket_addrs()
                .map(|iter| iter.collect::<Vec<_>>());
            let _ = tx.send(resolved);
        });
    if spawned.is_err() {
        return Err(transport("resolver thread could not start"));
    }
    match rx.recv_timeout(deadline) {
        Ok(Ok(addrs)) if addrs.is_empty() => Err(transport("no addresses resolved")),
        Ok(Ok(addrs)) => Ok(addrs),
        Ok(Err(error)) => Err(transport(&error.to_string())),
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            Err(transport("resolve deadline exceeded"))
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err(transport("resolver thread disconnected"))
        }
    }
}

impl OpenAiAdapter {
    /// Binds config to a target with the OpenAI-compatible shape.
    /// Refuses empty hosts and empty models loudly; clamps idle
    /// timeout to the ceiling.
    pub fn new(config: &ProviderConfig) -> Result<Self, ProviderError> {
        Self::with_shape(config, ApiShape::OpenAi)
    }

    /// Binds config to a target with an explicit matrix shape
    /// ([`crate::shape_for_provider`] maps names to shapes).
    pub fn with_shape(config: &ProviderConfig, shape: ApiShape) -> Result<Self, ProviderError> {
        let target = parse_target(&config.base_url)?;
        if config.model.is_empty() {
            return Err(ProviderError::Transport("empty model".to_string()));
        }
        // Refuse a credential that cannot be a header value before
        // the adapter ever connects: the key is later spliced into
        // the request head, so it must be printable and token-safe.
        let _ = shape.auth_headers(&config.api_key, &target.host)?;
        Ok(OpenAiAdapter {
            target,
            api_key: config.api_key.clone(),
            model: config.model.clone(),
            shape,
            credential: CredentialKind::Unspecified,
            connect_timeout: config.connect_timeout,
            idle_timeout: config.idle_timeout.min(MAX_IDLE_TIMEOUT),
        })
    }

    /// Records the credential provenance for route-aware callers.
    pub fn with_credential(mut self, credential: CredentialKind) -> Self {
        self.credential = credential;
        self
    }

    /// The credential provenance recorded on this adapter.
    pub fn credential(&self) -> CredentialKind {
        self.credential
    }

    /// The wire shape this adapter speaks.
    pub fn shape(&self) -> ApiShape {
        self.shape
    }

    /// The resolved upstream hostname for this adapter.
    pub fn host(&self) -> &str {
        &self.target.host
    }

    /// Checks the actual HTTP target, including its path prefix.
    pub fn matches_base_url(&self, base_url: &str) -> bool {
        parse_target(base_url).is_ok_and(|target| target == self.target)
    }

    /// Streams one chat request, delivering chunks to `on_chunk`
    /// and returning the terminal finish reason. `request.model`
    /// overrides the config model when non-empty.
    pub fn stream(
        &self,
        request: &ChatRequest,
        cancel: &CancelFlag,
        on_chunk: &mut dyn FnMut(Chunk),
    ) -> Result<FinishReason, ProviderError> {
        self.stream_with_heartbeat(request, cancel, &mut |event| {
            if let ProviderEvent::Chunk(chunk) = event {
                on_chunk(chunk);
            }
        })
    }

    /// Streams one chat request, handing every event to `on_event`.
    ///
    /// A [`ProviderEvent::Heartbeat`] is the read yielding: the
    /// provider is quiet and the turn is still live, so the caller
    /// can repaint and read the keyboard while the provider thinks.
    /// The idle deadline and the cancel flag stay in the read's own
    /// loop, so a quiet provider never freezes the surface and never
    /// outlives its deadline.
    pub fn stream_with_heartbeat(
        &self,
        request: &ChatRequest,
        cancel: &CancelFlag,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<FinishReason, ProviderError> {
        let model = self.model_for(request)?.to_string();
        let body = self.shape.chat_body(&model, request)?;
        let mut stream = Self::connect(&self.target, self.connect_timeout, self.idle_timeout)?;
        self.send(&mut stream, &model, &body)?;
        let mut conn = Conn::new(stream, self.idle_timeout, cancel, on_event);
        let (code, chunked, content_length) = Self::read_headers(&mut conn)?;
        if !(200..300).contains(&code) {
            let head = self.read_error_body(&mut conn, chunked, content_length)?;
            return Err(ProviderError::Status { code, head });
        }
        self.read_sse(&mut conn, chunked, content_length)
    }

    /// Lists models via the shape's models path and auth. The body
    /// is capped at [`MAX_MODELS_BODY_BYTES`]; non-2xx responses
    /// surface as `Status` with a scrubbed head.
    pub fn list_models(&self) -> Result<Vec<ModelInfo>, ProviderError> {
        let mut stream = Self::connect(&self.target, self.connect_timeout, self.idle_timeout)?;
        // The key touches only these header bytes, built here and
        // never logged or stored elsewhere. Without a key the auth
        // line is omitted whole: a blank line would truncate the
        // head, dropping everything after it.
        let auth = self.shape.auth_headers(&self.api_key, &self.target.host)?;
        let auth = if auth.is_empty() {
            String::new()
        } else {
            format!("{auth}\r\n")
        };
        let head = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\n{}Accept: application/json\r\nConnection: close\r\n\r\n",
            self.shape.models_path(&self.target.prefix),
            self.target.host,
            auth
        );
        stream.write_all(head.as_bytes()).map_err(io_error)?;
        stream.flush().map_err(io_error)?;
        // A catalog read has no turn to keep alive: the sink takes
        // nothing, and the cancel flag is never set.
        let cancel = CancelFlag::new();
        let mut sink = |_event: ProviderEvent| {};
        let mut conn = Conn::new(stream, self.idle_timeout, &cancel, &mut sink);
        let (code, chunked, content_length) = Self::read_headers(&mut conn)?;
        if !(200..300).contains(&code) {
            let head = self.read_error_body(&mut conn, chunked, content_length)?;
            return Err(ProviderError::Status { code, head });
        }
        let body =
            Self::read_body_bytes(&mut conn, chunked, content_length, MAX_MODELS_BODY_BYTES)?;
        self.shape.parse_models(&body)
    }

    /// Generates images: one `POST {prefix}/images/generations`
    /// exchange, base64 back. Refuses before connecting unless the
    /// adapter speaks the OpenAI shape and the model is an image
    /// model ([`crate::image_gen::image_gen_supported`]) — a chat
    /// model or a Messages/Gemini endpoint cannot run this call,
    /// so no byte is billed finding out.
    pub fn generate_images(
        &self,
        request: &crate::image_gen::ImageGenRequest,
    ) -> Result<Vec<crate::image_gen::GeneratedImage>, ProviderError> {
        if self.shape != crate::shapes::ApiShape::OpenAi {
            return Err(ProviderError::Transport(format!(
                "image generation needs an OpenAI-compatible endpoint, not {:?}",
                self.shape
            )));
        }
        if !crate::image_gen::image_gen_supported(self.shape, &request.model) {
            return Err(ProviderError::Transport(format!(
                "{:?} is not an image model",
                request.model
            )));
        }
        let body = crate::image_gen::request_body(request)?;
        let mut stream = Self::connect(&self.target, self.connect_timeout, self.idle_timeout)?;
        // The key touches only these header bytes, built here and
        // never logged or stored elsewhere (see `list_models`).
        let auth = self.shape.auth_headers(&self.api_key, &self.target.host)?;
        let auth = if auth.is_empty() {
            String::new()
        } else {
            format!("{auth}\r\n")
        };
        let head = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
            crate::image_gen::images_path(&self.target.prefix),
            self.target.host,
            auth,
            body.len()
        );
        stream.write_all(head.as_bytes()).map_err(io_error)?;
        stream.write_all(body.as_bytes()).map_err(io_error)?;
        stream.flush().map_err(io_error)?;
        // A generation read has no turn to keep alive: the sink
        // takes nothing, and the cancel flag is never set.
        let cancel = CancelFlag::new();
        let mut sink = |_event: ProviderEvent| {};
        let mut conn = Conn::new(stream, self.idle_timeout, &cancel, &mut sink);
        let (code, chunked, content_length) = Self::read_headers(&mut conn)?;
        if !(200..300).contains(&code) {
            let head = self.read_error_body(&mut conn, chunked, content_length)?;
            return Err(ProviderError::Status { code, head });
        }
        let body = Self::read_body_bytes(
            &mut conn,
            chunked,
            content_length,
            crate::image_gen::MAX_IMAGE_GEN_BYTES,
        )?;
        crate::image_gen::parse_response(&body)
    }

    fn model_for<'a>(&'a self, request: &'a ChatRequest) -> Result<&'a str, ProviderError> {
        if request.model.is_empty() {
            Ok(&self.model)
        } else {
            Ok(request.model.as_str())
        }
    }

    fn connect(
        target: &Target,
        connect_timeout: Duration,
        idle_timeout: Duration,
    ) -> Result<Stream, ProviderError> {
        let addrs = resolve_within(&target.host, target.port, connect_timeout)?;
        let mut last = transport("no addresses resolved");
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, connect_timeout) {
                Ok(stream) => {
                    stream
                        .set_read_timeout(Some(idle_timeout))
                        .map_err(io_error)?;
                    stream
                        .set_write_timeout(Some(connect_timeout))
                        .map_err(io_error)?;
                    if !target.tls {
                        let mut stream = Stream::Plain(stream);
                        stream.arm_poll()?;
                        return Ok(stream);
                    }
                    // TLS upgrade on the connected socket. The
                    // handshake runs inside the upgrade, while the
                    // socket still carries the connect deadline; the
                    // short poll interval is armed after it, so the
                    // handshake is not cut short by it.
                    match tls_upgrade(stream, &target.host) {
                        Ok(tls) => {
                            let mut stream = Stream::Tls(tls);
                            stream.arm_poll()?;
                            return Ok(stream);
                        }
                        Err(error) => last = error,
                    }
                }
                Err(e) => last = io_error(e),
            }
        }
        Err(last)
    }

    fn send(&self, stream: &mut Stream, model: &str, body: &str) -> Result<(), ProviderError> {
        let path = self.shape.chat_path(&self.target.prefix, model)?;
        // The key touches only these header bytes, built here and
        // never logged or stored elsewhere. Without a key the auth
        // line is omitted whole (see `list_models`).
        let auth = self.shape.auth_headers(&self.api_key, &self.target.host)?;
        let auth = if auth.is_empty() {
            String::new()
        } else {
            format!("{auth}\r\n")
        };
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.target.host,
            auth,
            body.len()
        );
        stream.write_all(head.as_bytes()).map_err(io_error)?;
        stream.write_all(body.as_bytes()).map_err(io_error)?;
        stream.flush().map_err(io_error)
    }

    fn read_exact_capped(
        conn: &mut Conn,
        buf: &mut Vec<u8>,
        mut need: usize,
        cap: usize,
    ) -> Result<(), ProviderError> {
        while need > 0 {
            let piece = conn.take_exact(need.min(8192))?;
            let room = cap.saturating_sub(buf.len());
            if piece.len() > room {
                return Err(ProviderError::Protocol(format!(
                    "response exceeds {cap} bytes"
                )));
            }
            buf.extend_from_slice(&piece);
            need -= piece.len();
        }
        Ok(())
    }

    /// Reads until `needle` appears; returns bytes before it.
    /// Over-read bytes stay buffered in the connection.
    fn read_until(conn: &mut Conn, needle: &[u8], cap: usize) -> Result<Vec<u8>, ProviderError> {
        let mut buf = Vec::new();
        loop {
            // Search before capping: a short line followed by
            // coalesced payload legitimately exceeds the cap with
            // the terminator at the front.
            if let Some(i) = find_subslice(&buf, needle) {
                let head = buf[..i].to_vec();
                conn.push_back(&buf[i + needle.len()..]);
                return Ok(head);
            }
            if buf.len() > cap {
                let sample = String::from_utf8_lossy(&buf[..buf.len().min(64)]).into_owned();
                return Err(ProviderError::Protocol(format!(
                    "header exceeds {cap} bytes, sample: {} buf_len={}",
                    token_clean(&sample, 64),
                    buf.len()
                )));
            }
            match conn.read_piece(1024)? {
                Some(piece) => buf.extend_from_slice(&piece),
                None => {
                    // Peer vanished mid-response: transport failure,
                    // retryable — never a framing verdict.
                    return Err(transport("connection closed mid-headers"));
                }
            }
        }
    }

    fn read_headers(conn: &mut Conn) -> Result<(u16, bool, Option<usize>), ProviderError> {
        let raw = Self::read_until(conn, b"\r\n\r\n", MAX_HEADER_BYTES)?;
        let text = std::str::from_utf8(&raw)
            .map_err(|_| ProviderError::Protocol("non-UTF8 headers".to_string()))?;
        let mut lines = text.split("\r\n");
        let status = lines.next().unwrap_or("");
        let code = parse_status(status)?;
        let mut transfer_coding: Option<bool> = None;
        let mut content_length = None;
        for line in lines {
            let lower = line.to_lowercase();
            if let Some(value) = lower.strip_prefix("transfer-encoding:") {
                if transfer_coding.is_some() {
                    return Err(ProviderError::Protocol(
                        "duplicate transfer-encoding".to_string(),
                    ));
                }
                // Exact-token match only: `chunked` decodes,
                // `identity` is a no-op, anything else (including
                // multi-coding lists and superstrings like
                // `xchunked`) is a framing this adapter cannot
                // honor, so it fails closed.
                let mut tokens = value.split(',').map(str::trim).filter(|t| !t.is_empty());
                let (Some(first), None) = (tokens.next(), tokens.next()) else {
                    return Err(ProviderError::Protocol(
                        "unsupported transfer-encoding".to_string(),
                    ));
                };
                transfer_coding = Some(match first {
                    "chunked" => true,
                    "identity" => false,
                    _ => {
                        return Err(ProviderError::Protocol(
                            "unsupported transfer-encoding".to_string(),
                        ))
                    }
                });
            } else if let Some(value) = lower.strip_prefix("content-length:") {
                if content_length.is_some() {
                    return Err(ProviderError::Protocol(
                        "duplicate content-length".to_string(),
                    ));
                }
                // Plain digits only: `usize` parsing would also
                // accept a leading `+`.
                let digits = value.trim();
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(ProviderError::Protocol("bad content-length".to_string()));
                }
                let n: usize = digits
                    .parse()
                    .map_err(|_| ProviderError::Protocol("bad content-length".to_string()))?;
                content_length = Some(n);
            }
        }
        let chunked = transfer_coding.unwrap_or(false);
        if chunked && content_length.is_some() {
            return Err(ProviderError::Protocol(
                "transfer-encoding conflicts with content-length".to_string(),
            ));
        }
        Ok((code, chunked, content_length))
    }

    /// Reads the head of an error body.
    ///
    /// The head is a diagnostic: only [`MAX_STATUS_BODY_HEAD`] bytes
    /// of it are kept, and the caller drops the connection as soon as
    /// it has the status, so nothing has to be drained. The read is
    /// bounded on three axes — the head cap, a peer that closes or
    /// stalls, and the socket's own idle timeout — so an endpoint
    /// that names a gigabyte, or drips one byte at a time, cannot
    /// hold the host open while it answers a status the client
    /// already has.
    fn read_error_body(
        &self,
        conn: &mut Conn,
        chunked: bool,
        content_length: Option<usize>,
    ) -> Result<String, ProviderError> {
        let mut body = Vec::new();
        if chunked {
            // The chunk framing says how much follows, and the head
            // is a prefix of the first chunk, so the framing is read
            // only as far as the head needs.
            while let Some(line) = Self::read_line_head(conn)? {
                let Ok(line) = std::str::from_utf8(&line) else {
                    break;
                };
                let size_text = line.split(';').next().unwrap_or("").trim();
                let Ok(size) = usize::from_str_radix(size_text, 16) else {
                    break;
                };
                if size == 0 {
                    break;
                }
                if !Self::read_head_bytes(conn, &mut body, size)? {
                    break;
                }
                if body.len() >= MAX_STATUS_BODY_HEAD {
                    break;
                }
                // The chunk's trailing CRLF.
                match conn.read_piece(2) {
                    Ok(Some(_)) => {}
                    // The head is a diagnostic: the status is the
                    // answer, so a body that ends early ends the
                    // head with it.
                    Ok(None) | Err(ReadError::Stalled) | Err(ReadError::Io(_)) => break,
                    Err(ReadError::Cancelled) => return Err(ProviderError::Cancelled),
                }
            }
        } else {
            // A declared length is a hint, not a licence: the head
            // stops at the cap whatever the endpoint declared.
            Self::read_head_bytes(conn, &mut body, content_length.unwrap_or(usize::MAX))?;
        }
        Ok(token_clean_with_key(
            &String::from_utf8_lossy(&body),
            MAX_STATUS_BODY_HEAD,
            &self.api_key,
        ))
    }

    /// Reads up to `want` bytes into the head, stopping at the cap,
    /// at `want`, at EOF, or when the peer stalls. `false` when the
    /// peer closed or stalled before `want` bytes arrived.
    fn read_head_bytes(
        conn: &mut Conn,
        body: &mut Vec<u8>,
        want: usize,
    ) -> Result<bool, ProviderError> {
        while body.len() < MAX_STATUS_BODY_HEAD && (body.len() as u64) < (want as u64) {
            match conn.read_piece(8192) {
                Ok(Some(piece)) => {
                    let room = MAX_STATUS_BODY_HEAD.saturating_sub(body.len());
                    body.extend_from_slice(&piece[..room.min(piece.len())]);
                }
                // A peer that closed or stalled ends the head: the
                // status is the answer, and the body was only ever a
                // diagnostic.
                Ok(None) => return Ok(false),
                Err(ReadError::Stalled) => return Ok(false),
                Err(ReadError::Cancelled) => return Err(ProviderError::Cancelled),
                Err(ReadError::Io(error)) => return Err(io_error(error)),
            }
        }
        Ok(true)
    }

    /// One CRLF-terminated line, or `None` when the peer closed or
    /// stalled before the line arrived.
    fn read_line_head(conn: &mut Conn) -> Result<Option<Vec<u8>>, ProviderError> {
        let mut buf = Vec::new();
        loop {
            match conn.read_piece(1024) {
                Ok(Some(piece)) => {
                    buf.extend_from_slice(&piece);
                    if let Some(at) = buf.windows(2).position(|window| window == b"\r\n") {
                        let line = buf[..at].to_vec();
                        conn.push_back(&buf[at + 2..]);
                        return Ok(Some(line));
                    }
                    if buf.len() > 256 {
                        return Ok(None);
                    }
                }
                Ok(None) => return Ok(None),
                Err(ReadError::Stalled) => return Ok(None),
                Err(ReadError::Cancelled) => return Err(ProviderError::Cancelled),
                Err(ReadError::Io(error)) => return Err(io_error(error)),
            }
        }
    }

    /// Reads the full body honoring framing, capped at `cap`.
    /// `truncate` keeps a prefix and drains the rest (error-body
    /// diagnostics); otherwise an over-cap body is `Protocol`.
    fn read_body_bytes(
        conn: &mut Conn,
        chunked: bool,
        content_length: Option<usize>,
        cap: usize,
    ) -> Result<Vec<u8>, ProviderError> {
        if chunked {
            let mut body = Vec::new();
            loop {
                let line = Self::read_until(conn, b"\r\n", 256)?;
                let line = std::str::from_utf8(&line)
                    .map_err(|_| ProviderError::Protocol("bad chunk size".to_string()))?;
                let size_text = line.split(';').next().unwrap_or("").trim();
                let size = usize::from_str_radix(size_text, 16)
                    .map_err(|_| ProviderError::Protocol("bad chunk size".to_string()))?;
                if size == 0 {
                    // Consume the trailing CRLF (trailers ignored).
                    let crlf = conn.take_exact(2)?;
                    if crlf != b"\r\n" {
                        return Err(ProviderError::Protocol("bad chunk framing".to_string()));
                    }
                    return Ok(body);
                }
                Self::read_exact_capped(conn, &mut body, size, cap)?;
                let crlf = conn.take_exact(2)?;
                if crlf != *b"\r\n" {
                    return Err(ProviderError::Protocol("bad chunk framing".to_string()));
                }
            }
        }
        match content_length {
            Some(n) => {
                let mut body = Vec::new();
                Self::read_exact_capped(conn, &mut body, n, cap)?;
                Ok(body)
            }
            // Close-delimited: read to EOF, capped.
            None => {
                let mut body = Vec::new();
                loop {
                    match conn.read_piece(8192)? {
                        Some(piece) => {
                            let room = cap.saturating_sub(body.len());
                            if piece.len() > room {
                                return Err(ProviderError::Protocol(format!(
                                    "response exceeds {cap} bytes"
                                )));
                            }
                            body.extend_from_slice(&piece);
                        }
                        None => return Ok(body),
                    }
                }
            }
        }
    }

    /// Incremental SSE loop: body bytes feed the line parser as
    /// they arrive, so chunks flow before the response
    /// completes. Cancel is checked after every delivery and every
    /// read; a set flag at `[DONE]` still reports `Cancelled`
    /// (cancel wins all ties).
    ///
    /// A read that *fails* while the flag is set is a cancel too. Without
    /// that, a cancel against a provider that has gone quiet was reported as
    /// the idle timeout it raced with, so the operator who pressed stop was
    /// told the provider failed.
    fn read_sse(
        &self,
        conn: &mut Conn,
        chunked: bool,
        content_length: Option<usize>,
    ) -> Result<FinishReason, ProviderError> {
        let mut progress = SseProgress::new();
        let cancel = conn.cancel;
        // Marker-less close with content already delivered (e.g. a
        // provider that finishes a turn by closing the stream after
        // the last delta without emitting an explicit `finish_reason`
        // or terminal marker): synthesize `Stop` so the call returns
        // cleanly. Truly empty streams (no deltas, no finish) still
        // error as truncated.
        let synthesize_marker_less = synthesize_marker_less_close;
        if chunked {
            loop {
                // Every read on this branch passes through
                // `cancel_wins`, so a cancel that races a quiet
                // provider over a chunked stream is reported as
                // `Cancelled`, not as the idle timeout it raced
                // with. The content-length branch below does the
                // same; the chunked branch used to skip it on three
                // reads (the chunk-size line, the trailing CRLF
                // after the `0` terminator, and the CRLF after each
                // chunk's data), and `turn.rs` then classified the
                // resulting transport error as retryable, paying a
                // 100 ms backoff plus two more socket opens for a
                // turn the operator stopped.
                let line = Self::read_until(conn, b"\r\n", 256)
                    .map_err(|error| cancel_wins(error, cancel))?;
                let line = std::str::from_utf8(&line)
                    .map_err(|_| ProviderError::Protocol("bad chunk size".to_string()))?;
                let size_text = line.split(';').next().unwrap_or("").trim();
                let size = usize::from_str_radix(size_text, 16)
                    .map_err(|_| ProviderError::Protocol("bad chunk size".to_string()))?;
                if size == 0 {
                    let crlf = conn
                        .take_exact(2)
                        .map_err(|error| cancel_wins(error, cancel))?;
                    if crlf != b"\r\n" {
                        return Err(ProviderError::Protocol("bad chunk framing".to_string()));
                    }
                    break;
                }
                let mut left = size;
                while left > 0 {
                    let piece = match conn.take_exact(left.min(8192)) {
                        Ok(piece) => piece,
                        Err(error) => return Err(cancel_wins(error, cancel)),
                    };
                    if self.feed_sse(conn, &mut progress, &piece)? {
                        return synthesize_marker_less(
                            progress.finish,
                            progress.delivered_content,
                            progress.calls_complete(),
                            self.shape.finish_then_close(),
                        );
                    }
                    left -= piece.len();
                }
                let crlf = conn
                    .take_exact(2)
                    .map_err(|error| cancel_wins(error, cancel))?;
                if crlf != b"\r\n" {
                    return Err(ProviderError::Protocol("bad chunk framing".to_string()));
                }
            }
        } else {
            // Content-Length or close-delimited: bounded stream of pieces.
            let mut left = content_length;
            loop {
                let max = match left {
                    Some(0) => break,
                    Some(n) => n.min(8192),
                    None => 8192,
                };
                match conn
                    .read_piece(max)
                    .map_err(|error| cancel_wins(error.into(), cancel))?
                {
                    Some(piece) => {
                        if let Some(n_left) = left.as_mut() {
                            *n_left -= piece.len();
                        }
                        if self.feed_sse(conn, &mut progress, &piece)? {
                            return synthesize_marker_less(
                                progress.finish,
                                progress.delivered_content,
                                progress.calls_complete(),
                                self.shape.finish_then_close(),
                            );
                        }
                    }
                    None => break,
                }
            }
            if left == Some(0) {
                // Exact-length body ended without a terminal
                // marker. Marker-less shapes (Gemini) end cleanly
                // here once the finish reason arrived; anything
                // else is the peer stopping early (retryable) —
                // unless content was already delivered, in which
                // case the close is a marker-less finish.
                self.flush_tail(conn, &mut progress);
                let tool_calls_complete = progress.calls_complete();
                progress.parser.finish()?;
                if self.shape.finish_then_close() {
                    return synthesize_marker_less(
                        progress.finish,
                        progress.delivered_content,
                        tool_calls_complete,
                        true,
                    );
                }
                return synthesize_marker_less(
                    progress.finish,
                    progress.delivered_content,
                    tool_calls_complete,
                    false,
                );
            }
            // Content-Length declared N, EOF after <N: the framing
            // signal (the complete declared payload) was not
            // received, so this is truncation, not a clean close.
            // A close-delimited stream has `left == None` and falls
            // through to the shared post-block, where EOF is the
            // legitimate close signal and `synthesize_marker_less`
            // maps it to a finish reason (Stop when content was
            // already delivered). The terminating-0-size chunk is
            // the chunked branch's equivalent framing signal; it is
            // handled above and is not affected by this guard.
            if let Some(remaining) = left {
                return Err(transport(&format!(
                    "truncated stream: declared Content-Length not delivered ({remaining} bytes short)"
                )));
            }
        }
        self.flush_tail(conn, &mut progress);
        let tool_calls_complete = progress.calls_complete();
        progress.parser.finish()?;
        if self.shape.finish_then_close() {
            // Marker-less shapes (Gemini) end by close after the
            // finish reason; close without one is truncation.
            return synthesize_marker_less(
                progress.finish,
                progress.delivered_content,
                tool_calls_complete,
                true,
            );
        }
        // EOF without a terminal marker: peer vanished mid-stream,
        // unless content was already delivered — a marker-less
        // finish from a provider that signals completion by close.
        synthesize_marker_less(
            progress.finish,
            progress.delivered_content,
            tool_calls_complete,
            false,
        )
    }

    /// The think-tag tail to deliver at a terminal close or a
    /// marker-less close: bytes the parser held behind a possible
    /// think tag are answer text once the stream ends with neither
    /// a finish reason nor a terminal marker carrying it.
    fn flush_tail(&self, conn: &mut Conn, progress: &mut SseProgress) {
        if let Some(tail) = self.shape.flush_tail(&mut progress.state) {
            progress.delivered_content = true;
            conn.deliver(ProviderEvent::Chunk(Chunk::Text(tail)));
        }
    }

    /// Feeds one piece through the parser; `true` when the shape's
    /// terminal marker ended the stream (the caller converts it to
    /// the finish). Gemini has no marker: EOF after a finish reason
    /// ends the turn (see the tails in [`Self::read_sse`]).
    ///
    /// The chunk goes to the connection's sink, so a chunk and a
    /// yield reach the caller through one borrow: the caller has to
    /// act on both with the same `&mut`.
    fn feed_sse(
        &self,
        conn: &mut Conn,
        progress: &mut SseProgress,
        piece: &[u8],
    ) -> Result<bool, ProviderError> {
        progress.total += piece.len();
        if progress.total > MAX_RESPONSE_BYTES {
            return Err(ProviderError::Protocol(format!(
                "response exceeds {MAX_RESPONSE_BYTES} bytes"
            )));
        }
        for line in progress.parser.push(piece)? {
            if self
                .shape
                .is_terminal_line(&mut progress.state, &line, conn.cancel)?
            {
                // The think-tag tail flushes here too, not only on
                // finish-reason lines: a `[DONE]` with no finish
                // ends the turn with the held bytes still unspoken.
                if let Some(tail) = self.shape.flush_tail(&mut progress.state) {
                    progress.delivered_content = true;
                    conn.deliver(ProviderEvent::Chunk(Chunk::Text(tail)));
                }
                return Ok(true);
            }
            // The configured key rides into the shape parser: every peer
            // string it echoes into a diagnostic passes the credential
            // funnel first, so a provider that echoes the key back
            // cannot publish it into the terminal or the journal.
            for chunk in self
                .shape
                .line_chunks(&mut progress.state, &line, &self.api_key)?
            {
                if let Chunk::Finish(reason) = chunk {
                    // Keep the FIRST finish the stream declares.
                    //
                    // The adapter comment always claimed this, but the
                    // assignment was unconditional. Gemini emits a
                    // synthetic `ToolCalls` when it sees a
                    // `functionCall` part and then a `STOP`
                    // finishReason line after it; the overwrite turned
                    // the turn's real verdict into `Stop` while tool
                    // deltas were still pending, so `finish_tool_calls`
                    // errored "provider emitted tool deltas without a
                    // tool_calls finish". In the other order the same
                    // overwrite hid a legitimate later reason. First
                    // wins, which is what the contract says and what
                    // the tool-call assembler needs.
                    progress.finish.get_or_insert(reason);
                }
                if conn.cancel.is_cancelled() {
                    return Err(ProviderError::Cancelled);
                }
                if let Chunk::Text(_) = &chunk {
                    progress.delivered_content = true;
                }
                if let Chunk::ToolCallDelta {
                    index,
                    id,
                    name,
                    arguments,
                } = &chunk
                {
                    progress.note_tool_call(*index, id, name, arguments);
                }
                conn.deliver(ProviderEvent::Chunk(chunk));
            }
        }
        if conn.cancel.is_cancelled() {
            return Err(ProviderError::Cancelled);
        }
        Ok(false)
    }
}

/// The SSE stream's own progress: what the parser has seen, what the
/// shape's state is, the finish reason, the bytes read, and whether
/// any content was delivered.
///
/// One value rather than six arguments: the read loop and the parser
/// feed have to carry the same state between them, and a struct makes
/// it one thing to pass.
struct SseProgress {
    parser: SseParser,
    state: SseStreamState,
    finish: Option<FinishReason>,
    total: usize,
    delivered_content: bool,
    /// Tool calls assembled from `Chunk::ToolCallDelta`, keyed by
    /// index — the provider-side mirror of what the turn-layer
    /// assembler validates. The marker-less close synthesis needs
    /// it: a close whose calls are all complete synthesizes a
    /// `ToolCalls` finish, while a close whose arguments stopped
    /// mid-flight stays the retryable `truncated stream` the
    /// retry contract discards partial state for.
    tool_calls: std::collections::BTreeMap<u32, ToolAssembly>,
    /// Set when an assembly bound trips; an over-bound call can
    /// never be complete, so its close remains truncation.
    tool_assembly_overflow: bool,
}

/// One streamed call's pieces, as they arrived. Bounds mirror the
/// turn-layer assembler's per-call caps so the mirror cannot outrun
/// what the turn layer would accept.
struct ToolAssembly {
    id: String,
    name: String,
    arguments: String,
}

impl SseProgress {
    fn new() -> Self {
        SseProgress {
            parser: SseParser::new(),
            state: SseStreamState::default(),
            finish: None,
            total: 0,
            delivered_content: false,
            tool_calls: std::collections::BTreeMap::new(),
            tool_assembly_overflow: false,
        }
    }

    fn note_tool_call(&mut self, index: u32, id: &str, name: &str, arguments: &str) {
        if self.tool_calls.len() >= MAX_ASSEMBLED_TOOL_CALLS
            && !self.tool_calls.contains_key(&index)
        {
            self.tool_assembly_overflow = true;
            return;
        }
        let call = self
            .tool_calls
            .entry(index)
            .or_insert_with(|| ToolAssembly {
                id: String::new(),
                name: String::new(),
                arguments: String::new(),
            });
        if !id.is_empty() {
            call.id = id.to_string();
        }
        if !name.is_empty() {
            call.name = name.to_string();
        }
        if call.arguments.len().saturating_add(arguments.len()) > MAX_ASSEMBLED_TOOL_ARGUMENT_BYTES
        {
            self.tool_assembly_overflow = true;
            return;
        }
        call.arguments.push_str(arguments);
    }

    /// Whether every streamed call is complete: indexes contiguous
    /// from 0, each with an id, a name, and arguments that parse as
    /// a JSON object — the same validity bar the turn-layer
    /// assembler enforces at a `ToolCalls` finish. A close with
    /// completeness synthesizes that finish; anything less stays
    /// the retryable truncation.
    fn calls_complete(&self) -> bool {
        if self.tool_calls.is_empty() || self.tool_assembly_overflow {
            return false;
        }
        for (expected, (index, call)) in self.tool_calls.iter().enumerate() {
            if *index != expected as u32 || call.id.is_empty() || call.name.is_empty() {
                return false;
            }
            match parse_json(call.arguments.as_bytes()) {
                Ok(JVal::Obj(_)) => {}
                _ => return false,
            }
        }
        true
    }
}

/// The provider-side mirror of the turn-layer assembler's bounds
/// (`MAX_TOOL_CALLS` / `MAX_TOOL_ARGUMENT_BYTES` in cli): the
/// close synthesis must not grow memory the caller would refuse.
const MAX_ASSEMBLED_TOOL_CALLS: usize = 32;
const MAX_ASSEMBLED_TOOL_ARGUMENT_BYTES: usize = 64 << 10;

/// One completed HTTP/1.1 exchange: status plus full body bytes.
/// Non-2xx statuses are data, not errors — OAuth device polling
/// answers `authorization_pending` as HTTP 400 with a JSON body,
/// so the caller maps status; only transport failures are `Err`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    /// HTTP status code.
    pub status: u16,
    /// Full response body (capped at the caller's `max_bytes`).
    pub body: Vec<u8>,
}

/// Default body ceiling for one-shot calls (token endpoints and
/// small catalog fetches answer small; registries pass bigger).
pub const MAX_HTTP_BODY_BYTES: usize = 64 << 10;

/// Splits a full `http(s)://` URL into its dial target and
/// request path. The path defaults to `/`; whitespace and
/// control bytes are refused so a crafted URL can never smuggle
/// a second request line past the request-line writer.
fn split_url(url: &str) -> Result<(Target, String), ProviderError> {
    let (scheme, rest) = match url.strip_prefix("http://") {
        Some(rest) => ("http://", rest),
        None => match url.strip_prefix("https://") {
            Some(rest) => ("https://", rest),
            None => {
                return Err(ProviderError::Transport(format!(
                    "URL must start with http:// or https://, got {url:?}"
                )));
            }
        },
    };
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return Err(ProviderError::Transport("URL has no host".to_string()));
    }
    if !path.starts_with('/') {
        return Err(ProviderError::Transport(
            "URL path must start with /".to_string(),
        ));
    }
    if path.bytes().any(|byte| byte <= 0x20 || byte == 0x7f) {
        return Err(ProviderError::Transport(
            "URL path holds whitespace/control bytes".to_string(),
        ));
    }
    let mut base = String::with_capacity(scheme.len() + authority.len());
    base.push_str(scheme);
    base.push_str(authority);
    Ok((parse_target(&base)?, path))
}

/// Renders caller-supplied header lines (`"Name: value"`). Names
/// are header-token chars, values carry no CTLs (so no injected
/// CRLF), and the transport-owned lines (`Host`,
/// `Content-Length`, `Connection`) are refused — the exchange
/// writes those itself, so a duplicate can never create
/// ambiguity about which one the server honors.
fn render_headers(lines: &[&str]) -> Result<String, ProviderError> {
    let mut out = String::new();
    for line in lines {
        let mut parts = line.splitn(2, ':');
        let (Some(name), Some(value)) = (parts.next(), parts.next()) else {
            return Err(ProviderError::Transport("header lacks ':'".to_string()));
        };
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        {
            return Err(ProviderError::Transport("bad header name".to_string()));
        }
        if value.bytes().any(|byte| byte < 0x20 || byte == 0x7f) {
            return Err(ProviderError::Transport(
                "header value holds control bytes".to_string(),
            ));
        }
        match name.to_lowercase().as_str() {
            "host" | "content-length" | "connection" => {
                return Err(ProviderError::Transport(format!(
                    "transport-owned header rejected: {name:?}"
                )));
            }
            _ => {}
        }
        out.push_str(name);
        out.push_str(": ");
        out.push_str(value.trim());
        out.push_str("\r\n");
    }
    Ok(out)
}

fn exchange(
    method: &str,
    url: &str,
    headers: &[&str],
    body: Option<&[u8]>,
    max_bytes: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
) -> Result<HttpResponse, ProviderError> {
    let (target, path) = split_url(url)?;
    if max_bytes == 0 || max_bytes > (8 << 20) {
        return Err(ProviderError::Transport(
            "http body cap out of range".to_string(),
        ));
    }
    let rendered = render_headers(headers)?;
    let mut stream = OpenAiAdapter::connect(&target, connect_timeout, idle_timeout)?;
    let mut head = String::with_capacity(rendered.len() + path.len() + 128);
    head.push_str(method);
    head.push(' ');
    head.push_str(&path);
    head.push_str(" HTTP/1.1\r\nHost: ");
    head.push_str(&target.host);
    head.push_str("\r\n");
    head.push_str(&rendered);
    head.push_str("Accept: application/json\r\n");
    if let Some(bytes) = body {
        head.push_str("Content-Type: application/x-www-form-urlencoded\r\nContent-Length: ");
        head.push_str(&bytes.len().to_string());
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(io_error)?;
    if let Some(bytes) = body {
        stream.write_all(bytes).map_err(io_error)?;
    }
    stream.flush().map_err(io_error)?;
    // A one-shot exchange has no turn to keep alive: the sink takes
    // nothing, and the cancel flag is never set.
    let cancel = CancelFlag::new();
    let mut sink = |_event: ProviderEvent| {};
    let mut conn = Conn::new(stream, idle_timeout, &cancel, &mut sink);
    let (status, chunked, content_length) = OpenAiAdapter::read_headers(&mut conn)?;
    let body = OpenAiAdapter::read_body_bytes(&mut conn, chunked, content_length, max_bytes)?;
    Ok(HttpResponse { status, body })
}

/// Blocking one-shot GET over the shared TCP+TLS transport.
/// Any completed exchange resolves `Ok` (see [`HttpResponse`]);
/// only dial/TLS/framing failures are `Err`.
pub fn http_get(
    url: &str,
    headers: &[&str],
    max_bytes: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
) -> Result<HttpResponse, ProviderError> {
    exchange(
        "GET",
        url,
        headers,
        None,
        max_bytes,
        connect_timeout,
        idle_timeout,
    )
}

/// Blocking one-shot form POST over the shared TCP+TLS
/// transport (OAuth token endpoints speak
/// `application/x-www-form-urlencoded`). Same `Ok`-on-exchange
/// contract as [`http_get`].
pub fn http_post_form(
    url: &str,
    headers: &[&str],
    body: &[u8],
    max_bytes: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
) -> Result<HttpResponse, ProviderError> {
    exchange(
        "POST",
        url,
        headers,
        Some(body),
        max_bytes,
        connect_timeout,
        idle_timeout,
    )
}

/// Why a read stopped.
#[derive(Debug)]
enum ReadError {
    /// The provider went quiet past the idle deadline.
    Stalled,
    /// The operator stopped the turn.
    Cancelled,
    /// The socket failed.
    Io(std::io::Error),
}

impl From<ReadError> for ProviderError {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Stalled => ProviderError::Timeout,
            ReadError::Cancelled => ProviderError::Cancelled,
            ReadError::Io(error) => io_error(error),
        }
    }
}

/// Buffered connection: every byte read from the socket is
/// accounted here, so a header read can never swallow body bytes
/// (the over-read bug that ate short mock responses). Dropping
/// closes the socket, which is also the cancel path's EOF signal
/// to a blocked peer.
///
/// The connection owns the read policy, because the read is where the
/// turn's liveness lives. The socket's read timeout is a short poll
/// interval, so a read that finds nothing hands control back to the
/// caller instead of freezing it for the whole idle deadline. The
/// idle deadline is measured from the last byte received, and the
/// cancel flag is checked on every poll — so a quiet provider costs
/// the caller a repaint, never a stuck surface.
struct Conn<'a> {
    stream: Stream,
    buf: Vec<u8>,
    /// The idle deadline: a provider silent for this long fails.
    idle: Duration,
    /// When the last byte arrived.
    last_byte: Instant,
    /// The flag that stops the turn.
    cancel: &'a CancelFlag,
    /// The caller's sink: chunks and yields both go here.
    sink: &'a mut dyn FnMut(ProviderEvent),
}

impl<'a> Conn<'a> {
    fn new(
        stream: Stream,
        idle: Duration,
        cancel: &'a CancelFlag,
        sink: &'a mut dyn FnMut(ProviderEvent),
    ) -> Self {
        Conn {
            stream,
            buf: Vec::new(),
            idle,
            last_byte: Instant::now(),
            cancel,
            sink,
        }
    }

    /// Returns over-read framing leftovers to the buffer.
    /// Leftovers are always NEWER than anything still buffered
    /// (buffered bytes were read from the socket earlier), so
    /// they are appended, never prepended — prepending inverts
    /// the stream whenever reads coalesce.
    fn push_back(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Hands one event to the caller: a chunk, or the yield a quiet
    /// provider earns.
    fn deliver(&mut self, event: ProviderEvent) {
        (self.sink)(event);
    }

    /// Up to `max` bytes, buffered stock first; `None` on clean
    /// EOF (only when the buffer is empty and the peer closed).
    ///
    /// A read that finds nothing within the poll interval is not a
    /// failure: the provider may be thinking, the operator may have
    /// pressed stop, and the surface needs to redraw. So the read
    /// checks the cancel flag and the idle deadline, hands the turn
    /// back through the sink, and tries again.
    fn read_piece(&mut self, max: usize) -> Result<Option<Vec<u8>>, ReadError> {
        loop {
            if !self.buf.is_empty() {
                let n = max.min(self.buf.len());
                return Ok(Some(self.buf.drain(..n).collect()));
            }
            let mut piece = vec![0u8; max.clamp(1, 8192)];
            let read = self.stream.read(&mut piece);
            match read {
                Ok(0) => return Ok(None),
                Ok(n) => {
                    piece.truncate(n);
                    self.last_byte = Instant::now();
                    return Ok(Some(piece));
                }
                // The poll interval elapsed with nothing to read.
                // Three things are true at once: the provider may
                // still be thinking, the operator may have pressed
                // stop, and the surface needs to redraw. The stop
                // wins over the deadline, and both are checked here
                // so neither waits for the other.
                Err(error) if is_stall(&error) => {
                    if self.cancel.is_cancelled() {
                        return Err(ReadError::Cancelled);
                    }
                    if self.last_byte.elapsed() >= self.idle {
                        return Err(ReadError::Stalled);
                    }
                    self.deliver(ProviderEvent::Heartbeat);
                }
                Err(error) => return Err(ReadError::Io(error)),
            }
        }
    }

    /// Exactly `n` bytes; short EOF is "closed mid-body".
    fn take_exact(&mut self, n: usize) -> Result<Vec<u8>, ProviderError> {
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            match self.read_piece(n - out.len())? {
                Some(piece) => out.extend_from_slice(&piece),
                None => {
                    // Peer vanished mid-response: transport failure,
                    // retryable — never a framing verdict.
                    return Err(transport("connection closed mid-body"));
                }
            }
        }
        Ok(out)
    }
}

impl fmt::Debug for OpenAiAdapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiAdapter")
            .field("target", &self.target)
            .field("api_key", &"<redacted>")
            .field("model", &self.model)
            .field("shape", &self.shape)
            .field("credential", &self.credential)
            .field("connect_timeout", &self.connect_timeout)
            .field("idle_timeout", &self.idle_timeout)
            .finish()
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_status(line: &str) -> Result<u16, ProviderError> {
    let mut parts = line.split(' ');
    match (parts.next(), parts.next()) {
        (Some(version), Some(code)) if version == "HTTP/1.0" || version == "HTTP/1.1" => code
            .parse::<u16>()
            .map_err(|_| ProviderError::Protocol(format!("bad status: {}", token_clean(line, 80)))),
        _ => Err(ProviderError::Protocol(format!(
            "bad status line: {}",
            token_clean(line, 80)
        ))),
    }
}

/// Incremental SSE line splitter. `push` returns complete lines
/// (without terminators); oversize buffered lines fail loudly.
#[derive(Debug)]
pub struct SseParser {
    buf: Vec<u8>,
}

impl SseParser {
    /// Empty parser.
    pub fn new() -> Self {
        SseParser { buf: Vec::new() }
    }

    /// Feeds bytes, returning newly completed lines.
    pub fn push(&mut self, bytes: &[u8]) -> Result<Vec<Vec<u8>>, ProviderError> {
        self.buf.extend_from_slice(bytes);
        let mut lines = Vec::new();
        while let Some(i) = self.buf.iter().position(|b| *b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=i).collect();
            line.pop(); // strip '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            if line.len() > MAX_LINE_BYTES {
                return Err(ProviderError::Protocol(format!(
                    "SSE line exceeds {MAX_LINE_BYTES} bytes"
                )));
            }
            lines.push(line);
        }
        if self.buf.len() > MAX_LINE_BYTES + 1 {
            return Err(ProviderError::Protocol(format!(
                "SSE line exceeds {MAX_LINE_BYTES} bytes"
            )));
        }
        Ok(lines)
    }

    /// End-of-stream check: a non-blank partial line means the
    /// stream was cut mid-line (peer vanished — retryable).
    pub fn finish(self) -> Result<(), ProviderError> {
        if self.buf.iter().all(|b| b.is_ascii_whitespace()) {
            Ok(())
        } else {
            Err(transport("stream cut mid-line"))
        }
    }
}

impl Default for SseParser {
    fn default() -> Self {
        SseParser::new()
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::resolve_within;
    use std::time::Duration;

    /// A bound means an error, not a hang: an unresolvable host resolves
    /// to a transport error inside the deadline rather than blocking the
    /// caller. (The timeout arm itself needs a deliberately slow
    /// resolver, which an offline gate cannot arrange.)
    #[test]
    fn an_unresolvable_host_answers_inside_the_deadline() {
        let error = resolve_within("wisp.invalid.example", 443, Duration::from_secs(5))
            .expect_err("an unresolvable host is a transport error");
        let _ = format!("{error}");
    }

    /// The loopback name the fixtures already dial resolves without a
    /// network, so the bound does not break the ordinary path.
    #[test]
    fn loopback_resolves_inside_the_deadline() {
        let addrs =
            resolve_within("localhost", 8080, Duration::from_secs(5)).expect("localhost resolves");
        assert!(!addrs.is_empty(), "at least one loopback address");
    }
}

#[cfg(test)]
mod redaction_tests {
    use crate::redact::{redact_credentials, token_clean, token_clean_with_key};

    /// An opaque key (no vendor prefix) echoed by the peer is
    /// redacted by exact comparison against the configured key.
    ///
    /// The shape-based redaction only catches known prefixes; a
    /// key like `opaque-test-key-123` echoed in a 4xx body passed
    /// through verbatim. Against the adapter's own key, the echo
    /// dies regardless of shape.
    #[test]
    fn the_configured_key_is_redacted_by_exact_comparison() {
        let key = "opaque-test-key-1234567890";
        let text = format!("invalid api key {key} for this account");
        // Shape redaction alone does not know this key.
        assert!(token_clean(&text, 2048).contains(key));
        let cleaned = token_clean_with_key(&text, 2048, key);
        assert!(!cleaned.contains(key), "the key never survives: {cleaned}");
        assert!(cleaned.contains("[redacted]"), "{cleaned}");
        assert!(
            cleaned.contains("invalid api key"),
            "prose survives: {cleaned}"
        );
        // An empty configured key changes nothing.
        assert_eq!(token_clean_with_key("hello", 2048, ""), "hello");
    }

    /// A credential echoed by the peer never reaches a diagnostic.
    ///
    /// `ProviderError::Status` keeps 2 KiB of the response body. Nothing
    /// scrubbed key-shaped runs, so an endpoint that repeats the request
    /// credential in its 4xx body wrote it into the error `Display`, the
    /// UI, and the journal. `token_clean` is the single funnel every
    /// peer-controlled string passes through; peer-echoed error bodies
    /// additionally compare against the configured key.
    #[test]
    fn a_credential_shaped_run_is_redacted() {
        for secret in [
            // 16 characters after the prefix: long enough for the redactor
            // to call it a credential run, short enough that the repository
            // secret scanner never mistakes the fixture for a real key and
            // encrypts it.
            "sk-proj-abcdefghijklmnop",
            "sk_abcdefghijklmnopqrstuvwxyz0123",
            "gsk_abcdefghijklmnopqrstuvwxyz",
            "AIzaSyABCDEFGHIJKLMNOPQRSTUVWXYZ123",
            "key-abcdefghijklmnopqrstuvwx",
        ] {
            let text = format!("401 Unauthorized for provided key {secret} (regenerate it)");
            let cleaned = token_clean(&text, 2048);
            assert!(
                !cleaned.contains(secret),
                "the key never survives: {cleaned}"
            );
            assert!(
                cleaned.contains("[redacted]"),
                "it is replaced, not dropped silently: {cleaned}"
            );
            assert!(
                cleaned.contains("401 Unauthorized"),
                "the diagnostic itself is preserved: {cleaned}"
            );
        }
        // The Authorization scheme, which is how the header is echoed.
        let bearer = token_clean("Authorization: Bearer abcdefghijklmnopqrstu", 2048);
        assert!(!bearer.contains("abcdefghijklmnopqrstu"), "{bearer}");
    }

    /// Ordinary prose is left alone.
    ///
    /// Over-redaction would make every diagnostic useless, so a prefix
    /// only counts when a long unbroken token follows it.
    #[test]
    fn a_short_or_word_shaped_run_is_not_redacted() {
        for text in [
            "sk- short token",
            "key-value pair invalid",
            "the disk-file path is missing",
            "Bearer malformed",
        ] {
            assert_eq!(redact_credentials(text), text, "prose survives: {text}");
        }
    }
}
