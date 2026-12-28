//! First-party filesystem plugin (EVE-23): bounded `fs/read`,
//! `fs/list`, `fs/write`, `fs/edit` over one scoped root.
//!
//! Path scoping is NOT a sandbox: absolute paths are resolved
//! (symlinks followed) and must stay under the root. Linux uses a
//! held root descriptor with `openat2` to close component-swap
//! races; hardlinks and a hostile root owner remain out of scope.
//! See `docs/design/fs-plugin-v0.md`.

use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, PluginManifest};
use pluginapi::RpcError;
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

/// Default per-read byte cap (also the default `limit`).
pub const MAX_READ_BYTES: usize = 32 * 1024;
/// Per-write content cap.
pub const MAX_WRITE_BYTES: usize = 64 * 1024;
/// Per-list entry cap.
pub const MAX_LIST_ENTRIES: usize = 1024;

/// Methods served by this plugin.
pub const METHODS: [&str; 4] = ["fs/read", "fs/list", "fs/write", "fs/edit"];

fn err(code: i32, message: impl Into<String>) -> RpcError {
    RpcError {
        code,
        message: message.into(),
    }
}

/// Path characters carried in a `-32010` reply. The frame layer caps
/// an error message at 1024 bytes, so an uncapped path breaks the
/// reply on a long-but-legal nested path just as surely as a quote
/// breaks it in one component.
const NOT_FOUND_PATH_CHARS: usize = 400;

/// Maps arbitrary text into the frame layer's token alphabet
/// (printable ASCII, no `"`/`\`), the same fold `wisp-git` and
/// `wisp-bash` apply to their diagnostics.
fn token_clean(text: &str, max_chars: usize) -> String {
    text.chars()
        .map(|c| match c {
            '"' => '\'',
            '\\' => '/',
            c if c.is_ascii_graphic() || c == ' ' => c,
            _ => ' ',
        })
        .take(max_chars)
        .collect()
}

/// Every `-32010` site carries a caller-supplied path, and
/// `Frame::validate` rejects an error message holding `"`, `\`, or a
/// byte outside 32..=126 — so an unfolded path made the plugin answer
/// an uncorrelated `-32603` and lose the code and the path together.
/// Folding and capping happen here so all seven call sites inherit
/// it rather than each having to remember.
fn not_found(what: impl Into<String>) -> RpcError {
    let what = what.into();
    err(
        -32010,
        format!("not-found: {}", token_clean(&what, NOT_FOUND_PATH_CHARS)),
    )
}

fn outside_root() -> RpcError {
    err(-32011, "outside-root: path escapes the plugin root")
}

/// The refusal for a path that is outside the root but *names* the
/// accepted form.
///
/// A model is never told the absolute root, so the absolute spellings
/// it reaches for — `/`, `/README.md` — are outside the root by
/// definition and land here. The bare "escapes the plugin root" told
/// it nothing it could act on: a session retried `/`, got the same
/// refusal, and then answered "unknown". This says what to write
/// instead, which is the difference between a dead end and a retry.
fn outside_root_with_hint() -> RpcError {
    err(
        -32011,
        "outside-root: path escapes the plugin root; use a path relative to it, such as README.md or .",
    )
}

fn conflict(what: impl Into<String>) -> RpcError {
    err(-32012, what.into())
}

fn too_large(what: impl Into<String>) -> RpcError {
    err(-32013, what.into())
}

fn wrong_type(what: impl Into<String>) -> RpcError {
    err(-32014, what.into())
}

fn io(error: std::io::Error) -> RpcError {
    err(
        -32015,
        format!("io: {}", token_clean(&error.to_string(), 200)),
    )
}

fn malformed(what: impl Into<String>) -> RpcError {
    err(-32602, format!("invalid-params: {}", what.into()))
}

/// Strict params: a JSON object with string or integer values only.
/// Bounded by the wire frame cap upstream; this parser adds no
/// allocation beyond the params themselves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Param {
    Str(String),
    Int(i64),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Params {
    fields: BTreeMap<String, Param>,
}

impl Params {
    fn get_str(&self, name: &str) -> Result<&str, RpcError> {
        match self.fields.get(name) {
            Some(Param::Str(value)) => Ok(value),
            Some(_) => Err(malformed(format!("{name} must be a string"))),
            None => Err(malformed(format!("missing {name}"))),
        }
    }

    fn get_int(&self, name: &str, default: i64) -> Result<i64, RpcError> {
        match self.fields.get(name) {
            None => Ok(default),
            Some(Param::Int(value)) => Ok(*value),
            Some(_) => Err(malformed(format!("{name} must be an integer"))),
        }
    }
}

struct Parser<'a> {
    text: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.text.get(self.pos).copied()
    }

    fn ws(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> Result<(), RpcError> {
        self.ws();
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(malformed("malformed params object"))
        }
    }

    fn hex4(&mut self) -> Result<u32, RpcError> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let digit = self.peek().ok_or_else(|| malformed("bad unicode escape"))?;
            self.pos += 1;
            value = value * 16
                + match digit {
                    b'0'..=b'9' => (digit - b'0') as u32,
                    b'a'..=b'f' => (digit - b'a' + 10) as u32,
                    b'A'..=b'F' => (digit - b'A' + 10) as u32,
                    _ => return Err(malformed("bad unicode escape")),
                };
        }
        Ok(value)
    }

    fn push_utf16(&self, out: &mut String, unit: u32) -> Result<(), RpcError> {
        if (0xD800..0xE000).contains(&unit) {
            return Err(malformed("bad unicode escape"));
        }
        char::from_u32(unit)
            .map(|c| out.push(c))
            .ok_or_else(|| malformed("bad unicode escape"))
    }

    fn string(&mut self) -> Result<String, RpcError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = self
                .peek()
                .ok_or_else(|| malformed("unterminated string"))?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = self.peek().ok_or_else(|| malformed("bad escape"))?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let high = self.hex4()?;
                            if (0xD800..0xDC00).contains(&high) {
                                if self.peek() == Some(b'\\')
                                    && self.text.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let low = self.hex4()?;
                                    if (0xDC00..0xE000).contains(&low) {
                                        let scalar =
                                            0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00);
                                        self.push_utf16(&mut out, scalar)?;
                                    } else {
                                        return Err(malformed("bad surrogate pair"));
                                    }
                                } else {
                                    return Err(malformed("lone surrogate"));
                                }
                            } else {
                                self.push_utf16(&mut out, high)?;
                            }
                        }
                        _ => return Err(malformed("bad escape")),
                    }
                }
                0x00..=0x1F => return Err(malformed("raw control in string")),
                _ => {
                    let rest = &self.text[self.pos - 1..];
                    let text =
                        std::str::from_utf8(rest).map_err(|_| malformed("params are not UTF-8"))?;
                    let c = text.chars().next().ok_or_else(|| malformed("params end"))?;
                    out.push(c);
                    self.pos += c.len_utf8() - 1;
                }
            }
        }
    }

    fn integer(&mut self) -> Result<i64, RpcError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let digits = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == digits {
            return Err(malformed("bad integer"));
        }
        std::str::from_utf8(&self.text[start..self.pos])
            .ok()
            .and_then(|text| text.parse::<i64>().ok())
            .ok_or_else(|| malformed("integer out of range"))
    }

    fn value(&mut self) -> Result<Param, RpcError> {
        self.ws();
        match self.peek() {
            Some(b'"') => Ok(Param::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => Ok(Param::Int(self.integer()?)),
            _ => Err(malformed("values must be strings or integers")),
        }
    }
}

/// Parses strict call params into a field map.
pub fn parse_params(raw: &[u8]) -> Result<Params, RpcError> {
    if !std::str::from_utf8(raw).is_ok() {
        return Err(malformed("params are not UTF-8"));
    }
    let mut parser = Parser { text: raw, pos: 0 };
    parser.expect(b'{')?;
    let mut params = Params::default();
    parser.ws();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
        parser.ws();
        if parser.pos != parser.text.len() {
            return Err(malformed("trailing bytes after params"));
        }
        return Ok(params);
    }
    loop {
        parser.ws();
        if parser.peek() != Some(b'"') {
            return Err(malformed("keys must be strings"));
        }
        let key = parser.string()?;
        parser.expect(b':')?;
        let value = parser.value()?;
        if params.fields.insert(key, value).is_some() {
            return Err(malformed("duplicate key"));
        }
        parser.ws();
        match parser.peek() {
            Some(b',') => {
                parser.pos += 1;
            }
            Some(b'}') => {
                parser.pos += 1;
                break;
            }
            _ => return Err(malformed("malformed params object")),
        }
    }
    parser.ws();
    if parser.pos != parser.text.len() {
        return Err(malformed("trailing bytes after params"));
    }
    Ok(params)
}

/// The user's `path` resolved against the plugin root, before any
/// containment check.
///
/// Both spellings are accepted, and both go through the same prefix
/// checks afterwards, so neither can leave the root:
///
/// * a path **relative to the root** — `README.md`, `src/main.rs`.
///   This is the form a model naturally writes, and the form the tool
///   descriptions promise ("a file under the plugin root").
/// * an **absolute** path already inside the root.
///
/// A relative path is joined, never canonicalized here: the join keeps
/// any `..` component visible to the caller's component check, which
/// refuses it rather than folding it. Returning a lexical path also
/// means a file that does not exist yet still resolves for creation —
/// `fs/write` depends on that.
fn rooted(root: &Path, path: &str) -> Result<(PathBuf, PathBuf), RpcError> {
    if path.is_empty() {
        return Err(outside_root());
    }
    let canonical_root = std::fs::canonicalize(root).map_err(io)?;
    if !canonical_root.is_dir() {
        return Err(io(std::io::Error::other("plugin root is not a directory")));
    }
    let candidate = Path::new(path);
    let candidate = if candidate.is_absolute() {
        if candidate.starts_with(&canonical_root) {
            candidate.to_path_buf()
        } else {
            resolve_absolute_candidate(&canonical_root, candidate)?
        }
    } else {
        canonical_root.join(candidate)
    };
    Ok((canonical_root, candidate))
}

/// Resolves an absolute path that does not spell the canonical root
/// lexically. A system temp root such as `/var` on macOS is a symlink
/// into `/private/var`, so a caller naming the canonical root through
/// such an ancestor must still land under it. The deepest existing
/// ancestor is canonicalized and the remaining normal components are
/// appended; the final path must be under the root.
fn resolve_absolute_candidate(
    canonical_root: &Path,
    candidate: &Path,
) -> Result<PathBuf, RpcError> {
    let Some(leaf) = candidate.file_name() else {
        return Err(outside_root_with_hint());
    };
    let mut existing = candidate.parent().unwrap_or_else(|| Path::new("/"));
    let mut tail: Vec<std::ffi::OsString> = vec![leaf.to_os_string()];
    while !existing.exists() {
        let Some(parent) = existing.parent() else {
            return Err(outside_root_with_hint());
        };
        let Some(name) = existing.file_name() else {
            return Err(outside_root_with_hint());
        };
        tail.push(name.to_os_string());
        existing = parent;
    }
    let mut resolved = std::fs::canonicalize(existing).map_err(io)?;
    for component in tail.iter().rev() {
        let component_path = Path::new(component);
        let mut parts = component_path.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(_)), None) => resolved.push(component_path),
            _ => return Err(outside_root()),
        }
    }
    if !resolved.starts_with(canonical_root) {
        return Err(outside_root_with_hint());
    }
    Ok(resolved)
}

/// Resolves `path` under `root`: relative to the root or already
/// absolute inside it, symlinks resolved via the deepest existing
/// ancestor, lexical remainder folded without ever popping above the
/// canonical root. Non-existent tails resolve for creation; nothing is
/// created here.
pub fn scope_path(root: &Path, path: &str) -> Result<PathBuf, RpcError> {
    let (canonical_root, candidate) = rooted(root, path)?;
    let candidate = candidate.as_path();
    // Deepest existing ancestor, collecting the unresolved tail.
    let mut existing = candidate;
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if existing.exists() {
            break;
        }
        let Some(parent) = existing.parent() else {
            return Err(not_found(path));
        };
        tail.push(
            existing
                .file_name()
                .ok_or_else(outside_root)?
                .to_os_string(),
        );
        existing = parent;
    }
    let mut resolved = std::fs::canonicalize(existing).map_err(io)?;
    for component in tail.iter().rev() {
        let component_path = Path::new(component);
        let mut parts = component_path.components();
        match (parts.next(), parts.next()) {
            (Some(Component::Normal(_)), None) => resolved.push(component_path),
            _ => return Err(outside_root()),
        }
        // A normal component cannot be `..`, but a trailing `..`
        // tail segment still must not pop above the root.
        if !resolved.starts_with(&canonical_root) {
            return Err(outside_root());
        }
    }
    if !resolved.starts_with(&canonical_root) {
        return Err(outside_root());
    }
    Ok(resolved)
}

#[cfg(target_os = "linux")]
fn syscall_error(error: rustix::io::Errno) -> std::io::Error {
    std::io::Error::from_raw_os_error(error.raw_os_error())
}

#[cfg(target_os = "linux")]
fn scoped_error(error: rustix::io::Errno, path: &Path) -> RpcError {
    let raw = error.raw_os_error();
    if raw == 18 || raw == 40 {
        return outside_root();
    }
    let error = syscall_error(error);
    if error.kind() == std::io::ErrorKind::NotFound {
        not_found(path.display().to_string())
    } else {
        io(error)
    }
}

/// A Linux capability root: every path operation is relative to this
/// held directory descriptor. `openat2` prevents component swaps and
/// symlink/magic-link escapes without trusting a second pathname check.
#[cfg(target_os = "linux")]
struct ScopedRoot {
    file: std::fs::File,
}

#[cfg(target_os = "linux")]
impl ScopedRoot {
    fn open(root: &Path) -> Result<Self, RpcError> {
        use rustix::fs::{open, Mode, OFlags};
        let fd = open(
            root,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| scoped_error(error, root))?;
        Ok(Self {
            file: std::fs::File::from(fd),
        })
    }

    fn open_existing(&self, relative: &Path) -> Result<std::fs::File, RpcError> {
        self.open_existing_with_symlinks(relative, true)
    }

    fn open_existing_with_symlinks(
        &self,
        relative: &Path,
        follow_symlinks: bool,
    ) -> Result<std::fs::File, RpcError> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
        let mut resolve = ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS;
        if !follow_symlinks {
            resolve |= ResolveFlags::NO_SYMLINKS;
        }
        let fd = openat2(
            &self.file,
            relative,
            OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
            Mode::empty(),
            resolve,
        )
        .map_err(|error| scoped_error(error, relative))?;
        Ok(std::fs::File::from(fd))
    }

    fn open_parent(&self, relative: &Path) -> Result<(std::fs::File, String), RpcError> {
        use rustix::fs::{openat2, Mode, OFlags, ResolveFlags};
        let parent = relative
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = relative
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty() && *name != "." && *name != "..")
            .ok_or_else(outside_root)?
            .to_string();
        let fd = openat2(
            &self.file,
            parent,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|error| scoped_error(error, parent))?;
        Ok((std::fs::File::from(fd), name))
    }

    fn place_atomic(
        &self,
        relative: &Path,
        bytes: &[u8],
        original: Option<&[u8]>,
    ) -> Result<(), RpcError> {
        use rustix::fs::{openat, renameat, unlinkat, AtFlags, Mode, OFlags};
        let (parent, name) = self.open_parent(relative)?;
        let pid = std::process::id();
        for _ in 0..MAX_TEMP_ATTEMPTS {
            let sequence = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let temp = format!(".wisp-fs-{pid}-{sequence}.tmp");
            // The replacement keeps the PERMISSION bits of the file
            // it replaces: a script that was executable stays
            // executable, and a file that was owner-only stays
            // owner-only. A file being created gets 0600, which is
            // what this branch already did.
            //
            // Masked to 0o777. The full mode carried setuid/setgid
            // through an edit, so rewriting a 04755 file left the new
            // CONTENT setuid-root-executable — the edit changed what
            // the file runs while keeping the privilege it runs with.
            // The same applies to sticky and any future bit; this
            // branch owns permissions, not privilege elevation.
            let mode = target_mode_at(&parent, &name)
                .map(inheritable_mode)
                .unwrap_or(Mode::RUSR | Mode::WUSR);
            let fd = match openat(
                &parent,
                &temp,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                mode,
            ) {
                Ok(fd) => fd,
                Err(error) if error == rustix::io::Errno::EXIST => continue,
                Err(error) => return Err(scoped_error(error, relative)),
            };
            let mut file = std::fs::File::from(fd);
            let result = (|| -> Result<(), RpcError> {
                file.write_all(bytes).map_err(io)?;
                file.sync_all().map_err(io)?;
                drop(file);
                if let Some(original) = original {
                    let current = openat(
                        &parent,
                        &name,
                        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                        Mode::empty(),
                    )
                    .map_err(|error| scoped_error(error, relative))?;
                    check_original(std::fs::File::from(current), original)?;
                }
                renameat(&parent, &temp, &parent, &name)
                    .map_err(|error| scoped_error(error, relative))?;
                parent.sync_all().map_err(io)
            })();
            if result.is_err() {
                let _ = unlinkat(&parent, &temp, AtFlags::empty());
            }
            return result;
        }
        Err(io(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "temp file contention",
        )))
    }
}

#[cfg(target_os = "linux")]
fn open_scoped_file(root: &Path, relative: &Path) -> Result<std::fs::File, RpcError> {
    ScopedRoot::open(root)?.open_existing(relative)
}

#[cfg(not(target_os = "linux"))]
fn open_scoped_file(root: &Path, relative: &Path) -> Result<std::fs::File, RpcError> {
    let path = scope_path(root, &relative.to_string_lossy())?;
    std::fs::File::open(path).map_err(io)
}

/// Resolves `path` to the lexical relative path under `root` that the
/// filesystem plugin operates on: relative paths are joined to the
/// root, and absolute paths that resolve inside the root are accepted.
pub fn relative_scoped_path(root: &Path, path: &str) -> Result<PathBuf, RpcError> {
    let (canonical_root, candidate) = rooted(root, path)?;
    let relative = candidate
        .strip_prefix(&canonical_root)
        .map_err(|_| outside_root())?;
    let mut clean = PathBuf::new();
    for component in relative.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(outside_root()),
        }
    }
    if clean.as_os_str().is_empty() {
        clean.push(".");
    }
    Ok(clean)
}

fn op_read(root: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let relative = relative_scoped_path(root, params.get_str("path")?)?;
    let offset = params.get_int("offset", 0)?;
    let limit = params.get_int("limit", MAX_READ_BYTES as i64)?;
    if offset < 0 || limit < 0 {
        return Err(malformed("offset/limit must be non-negative"));
    }
    if limit as u64 > MAX_READ_BYTES as u64 {
        return Err(too_large(format!("limit over {MAX_READ_BYTES}")));
    }
    let mut file = open_scoped_file(root, &relative)?;
    let meta = file.metadata().map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            not_found(relative.display().to_string())
        } else {
            io(error)
        }
    })?;
    if !meta.is_file() {
        return Err(wrong_type("not-a-file"));
    }
    // Bounded window read: seek plus take, so a multi-gigabyte file
    // costs the window, never the file. The whole-file read it
    // replaces OOM-killed the plugin on large inputs.
    let len = meta.len();
    if offset as u64 > len {
        return Err(too_large("offset past end of file"));
    }
    file.seek(SeekFrom::Start(offset as u64)).map_err(io)?;
    let mut window = Vec::new();
    file.take(limit as u64)
        .read_to_end(&mut window)
        .map_err(io)?;
    Ok(window)
}

fn op_list(root: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let requested = params.get_str("path")?;
    let relative = relative_scoped_path(root, requested)?;
    let mut names: Vec<String> = Vec::new();
    #[cfg(target_os = "linux")]
    {
        let directory = open_scoped_file(root, &relative)?;
        if !directory.metadata().map_err(io)?.is_dir() {
            return Err(wrong_type("not-a-dir"));
        }
        let entries = rustix::fs::Dir::read_from(&directory).map_err(|error| io(error.into()))?;
        for entry in entries {
            let entry = entry.map_err(|error| io(error.into()))?;
            let name = std::str::from_utf8(entry.file_name().to_bytes()).map_err(|_| {
                io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "non-utf8-name",
                ))
            })?;
            if name != "." && name != ".." {
                names.push(name.to_string());
            }
            // The cap is INCLUSIVE — a tree of exactly MAX entries
            // lists — which is what `> MAX` after the push expresses:
            // MAX pushes succeed and the (MAX+1)th is refused.
            if names.len() > MAX_LIST_ENTRIES {
                return Err(too_large(format!("over {MAX_LIST_ENTRIES} entries")));
            }
        }
    }
    #[cfg(not(target_os = "linux"))]
    let path = scope_path(root, requested)?;
    #[cfg(not(target_os = "linux"))]
    if !path.is_dir() {
        return Err(if path.exists() {
            wrong_type("not-a-dir")
        } else {
            not_found(path.display().to_string())
        });
    }
    #[cfg(not(target_os = "linux"))]
    for entry in std::fs::read_dir(&path).map_err(io)? {
        let entry = entry.map_err(io)?;
        let name = entry.file_name().into_string().map_err(|_| {
            io(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "non-utf8-name",
            ))
        })?;
        names.push(name);
        if names.len() > MAX_LIST_ENTRIES {
            return Err(too_large(format!("over {MAX_LIST_ENTRIES} entries")));
        }
    }
    names.sort();
    Ok(names.join("\n").into_bytes())
}

static TEMP_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Temp-name contention bound: a planted sibling errors instead of
/// redirecting, so retries always terminate.
const MAX_TEMP_ATTEMPTS: u64 = 100;

/// Atomic file placement: exclusive temp sibling plus rename, so a
/// failed edit never leaves a half-written file. The temp opens
/// `create_new` (`O_EXCL`): a pre-planted symlink or file errors
/// instead of hijacking the write, and the process id in the name
/// keeps concurrent plugins from sharing counter space. File and
/// parent-dir fsyncs match the Linux branch, so a crash leaves the
/// old or the new file, never a torn replacement.
#[cfg(not(target_os = "linux"))]
fn place_atomic(path: &Path, bytes: &[u8], original: Option<&[u8]>) -> Result<(), RpcError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| not_found(path.display().to_string()))?;
    if !parent.is_dir() {
        return Err(not_found(parent.display().to_string()));
    }
    let pid = std::process::id();
    for _ in 0..MAX_TEMP_ATTEMPTS {
        let id = TEMP_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let temp = parent.join(format!(".wisp-fs-{pid}-{id}.tmp"));
        // The replacement keeps the mode of the file it replaces: a
        // script that was executable stays executable, and a file
        // that was owner-only stays owner-only. A file that is
        // being created gets 0600, which is what the Linux branch
        // already did.
        let mode = target_mode(path).unwrap_or(0o600);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let file = match options.open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io(error)),
        };
        let write = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = file;
            file.write_all(bytes)?;
            // Durability parity with the Linux branch: the content
            // hits the disk before the rename, and the directory
            // entry after it, so a crash leaves either the old or
            // the new file, never a torn replacement. The dir open
            // is Unix-only: std cannot open a directory on Windows.
            file.sync_all()?;
            drop(file);
            if let Some(original) = original {
                if !std::fs::symlink_metadata(path)?.file_type().is_file() {
                    return Err(std::io::Error::other("stale edit: target changed"));
                }
                check_original(std::fs::File::open(path)?, original)
                    .map_err(|error| std::io::Error::other(error.message))?;
            }
            std::fs::rename(&temp, path)?;
            #[cfg(unix)]
            std::fs::File::open(parent)?.sync_all()?;
            Ok(())
        })();
        if write.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        return write.map_err(io);
    }
    Err(io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "temp file contention",
    )))
}

fn op_write(root: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let relative = relative_scoped_path(root, params.get_str("path")?)?;
    let content = params.get_str("content")?;
    if content.len() > MAX_WRITE_BYTES {
        return Err(too_large(format!("content over {MAX_WRITE_BYTES}")));
    }
    #[cfg(target_os = "linux")]
    ScopedRoot::open(root)?.place_atomic(&relative, content.as_bytes(), None)?;
    #[cfg(not(target_os = "linux"))]
    place_atomic(
        &scope_path(root, params.get_str("path")?)?,
        content.as_bytes(),
        None,
    )?;
    Ok(format!("wrote {} bytes", content.len()).into_bytes())
}

/// Reads the bounded byte image used by a text replacement. The host
/// also uses this reader to verify the edit's before and after images.
pub fn read_edit_source(root: &Path, path: &str) -> Result<Vec<u8>, RpcError> {
    let relative = relative_scoped_path(root, path)?;
    #[cfg(not(target_os = "linux"))]
    if !std::fs::metadata(scope_path(root, path)?)
        .map_err(io)?
        .is_file()
    {
        return Err(wrong_type("not-a-file"));
    }
    let file = open_scoped_file(root, &relative)?;
    read_edit_image(file)
}

/// Read a bounded regular file for repository search, excluding symbolic links.
pub fn read_search_source(root: &Path, path: &str) -> Result<Vec<u8>, RpcError> {
    let relative = relative_scoped_path(root, path)?;
    #[cfg(target_os = "linux")]
    let file = ScopedRoot::open(root)?.open_existing_with_symlinks(&relative, false)?;
    #[cfg(not(target_os = "linux"))]
    let file = {
        let candidate = root.canonicalize().map_err(io)?.join(&relative);
        let canonical = candidate.canonicalize().map_err(io)?;
        if candidate != canonical || !std::fs::metadata(&canonical).map_err(io)?.is_file() {
            return Err(wrong_type("not-a-regular-file"));
        }
        std::fs::File::open(canonical).map_err(io)?
    };
    read_edit_image(file)
}

fn check_original(current: std::fs::File, original: &[u8]) -> Result<(), RpcError> {
    if read_edit_image(current)? != original {
        return Err(conflict("stale edit: file changed during replacement"));
    }
    Ok(())
}

fn read_edit_image(file: std::fs::File) -> Result<Vec<u8>, RpcError> {
    let meta = file.metadata().map_err(io)?;
    if !meta.is_file() {
        return Err(wrong_type("not-a-file"));
    }
    if meta.len() > MAX_WRITE_BYTES as u64 {
        return Err(too_large(format!("file over {MAX_WRITE_BYTES}")));
    }
    let mut bytes = Vec::new();
    file.take(MAX_WRITE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() > MAX_WRITE_BYTES {
        return Err(too_large(format!("file over {MAX_WRITE_BYTES}")));
    }
    Ok(bytes)
}

fn op_edit(root: &Path, params: &Params) -> Result<Vec<u8>, RpcError> {
    let relative = relative_scoped_path(root, params.get_str("path")?)?;
    let expected = params.get_str("expected")?;
    let replacement = params.get_str("replacement")?;
    if expected.is_empty() {
        return Err(malformed("expected must be non-empty"));
    }
    if replacement.len() > MAX_WRITE_BYTES {
        return Err(too_large(format!("replacement over {MAX_WRITE_BYTES}")));
    }
    let bytes = read_edit_source(root, params.get_str("path")?)?;
    let needle = expected.as_bytes();
    let mut matches = Vec::new();
    let mut from = 0;
    while let Some(index) = bytes[from..]
        .windows(needle.len())
        .position(|w| w == needle)
    {
        matches.push(from + index);
        from += index + 1;
        if matches.len() > 1 {
            break;
        }
    }
    match matches.len() {
        0 => Err(conflict("stale edit: expected text not found")),
        2.. => Err(conflict(
            "ambiguous edit: expected text occurs more than once",
        )),
        _ => {
            let at = matches[0];
            let mut next = Vec::with_capacity(bytes.len() + replacement.len());
            next.extend_from_slice(&bytes[..at]);
            next.extend_from_slice(replacement.as_bytes());
            next.extend_from_slice(&bytes[at + needle.len()..]);
            if next.len() > MAX_WRITE_BYTES {
                return Err(too_large(format!("edited file over {MAX_WRITE_BYTES}")));
            }
            #[cfg(target_os = "linux")]
            ScopedRoot::open(root)?.place_atomic(&relative, &next, Some(&bytes))?;
            #[cfg(not(target_os = "linux"))]
            place_atomic(
                &scope_path(root, params.get_str("path")?)?,
                &next,
                Some(&bytes),
            )?;
            Ok(b"replaced 1 occurrence".to_vec())
        }
    }
}

/// Dispatches one call against `root` (already canonicalized by the
/// host process at startup; re-resolved per call here).
pub fn dispatch(root: &Path, method: &str, params: &[u8]) -> Result<Vec<u8>, RpcError> {
    let params = parse_params(params)?;
    match method {
        "fs/read" => op_read(root, &params),
        "fs/list" => op_list(root, &params),
        "fs/write" => op_write(root, &params),
        "fs/edit" => op_edit(root, &params),
        _ => Err(RpcError::unknown_method()),
    }
}

/// Registry manifest for host-side staging: the plugin id plus its
/// four tool contributions.
pub fn manifest() -> PluginManifest {
    PluginManifest {
        id: corelib::ids::PluginId::new("eve-fs").expect("static id"),
        contributions: METHODS
            .iter()
            .map(|name| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: name.to_string(),
            })
            .collect(),
    }
}

/// Approval catalog descriptors for host-side policy wiring.
pub fn descriptors() -> Vec<ToolDescriptor> {
    fn field(name: &str, kind: ParamKind) -> ParamField {
        ParamField {
            name: name.to_string(),
            kind,
        }
    }
    vec![
        ToolDescriptor {
            name: "fs/read".to_string(),
            description: "read a byte range of a file under the plugin root".to_string(),
            params: ParamSchema {
                required: vec![field("path", ParamKind::String)],
                optional: vec![
                    field("offset", ParamKind::Integer),
                    field("limit", ParamKind::Integer),
                ],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: "fs/list".to_string(),
            description: "list entry names of a directory under the plugin root".to_string(),
            params: ParamSchema {
                required: vec![field("path", ParamKind::String)],
                optional: vec![],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: "fs/write".to_string(),
            description: "create or replace a whole file under the plugin root".to_string(),
            params: ParamSchema {
                required: vec![
                    field("path", ParamKind::String),
                    field("content", ParamKind::String),
                ],
                optional: vec![],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: "fs/edit".to_string(),
            description: "replace the single occurrence of expected text".to_string(),
            params: ParamSchema {
                required: vec![
                    field("path", ParamKind::String),
                    field("expected", ParamKind::String),
                    field("replacement", ParamKind::String),
                ],
                optional: vec![],
            },
            shaping: Default::default(),
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An OS error carrying hostile bytes stays a correlated `-32015`:
    /// `io` folds the message through `token_clean` like every other
    /// diagnostic, so a quote, a backslash, a control byte, or
    /// non-ASCII in the error text cannot flip the reply into an
    /// uncorrelated `-32603` that loses the code with the message.
    #[test]
    fn a_hostile_os_error_stays_a_correlated_io_refusal() {
        fn encodes_as_a_token(message: &str) -> bool {
            !message.is_empty()
                && message.len() <= 1024
                && message
                    .bytes()
                    .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
        }

        let hostile = std::io::Error::new(
            std::io::ErrorKind::Other,
            "qu\"ote back\\slash \u{7} caf\u{e9}",
        );
        let reply = io(hostile);
        assert_eq!(reply.code, -32015, "still io, not a downgrade");
        assert!(
            encodes_as_a_token(&reply.message),
            "the message survives Frame::validate: {}",
            reply.message
        );
        assert!(
            reply.message.starts_with("io: "),
            "the code prefix is kept: {}",
            reply.message
        );
    }
}

/// The mode a replacement inherits from the file it replaces.
///
/// Permission bits only. A replacement is written to a temp file and
/// renamed over the target, and a rename preserves the temp file's
/// mode — the kernel strips setuid only when a non-owner writes a file
/// in place. Carrying the full mode therefore made an ordinary edit of
/// a 04755 file produce setuid content: the edit changed what the file
/// runs while keeping the privilege it runs with.
#[cfg(target_os = "linux")]
fn inheritable_mode(mode: rustix::fs::Mode) -> rustix::fs::Mode {
    rustix::fs::Mode::from_bits_truncate(mode.bits() & 0o777)
}

#[cfg(target_os = "linux")]
fn target_mode_at(parent: &std::fs::File, name: &str) -> Option<rustix::fs::Mode> {
    let stat = rustix::fs::statat(parent, name, rustix::fs::AtFlags::SYMLINK_NOFOLLOW).ok()?;
    Some(rustix::fs::Mode::from_raw_mode(stat.st_mode))
}

/// The mode of the file being replaced, or `None` when there is
/// none yet. Permission bits only (0o777): a full mode would
/// carry setuid/setgid onto the replacement through the
/// temp-plus-rename placement, the non-Linux twin of the Linux
/// branch's `inheritable_mode` masking.
#[cfg(not(target_os = "linux"))]
fn target_mode(path: &Path) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let metadata = std::fs::symlink_metadata(path).ok()?;
        return Some(metadata.permissions().mode() & 0o777);
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        None
    }
}

#[cfg(all(test, target_os = "linux"))]
mod mode_tests {
    use super::*;

    /// The inherited mode is masked to permission bits.
    ///
    /// `place_atomic` writes a temp file with the target's mode and
    /// renames it over the target. A rename preserves the temp file's
    /// mode, and the kernel only strips setuid when a non-owner writes
    /// a file IN PLACE — so an unmasked mode carried 04755 onto the
    /// new content, making an ordinary edit produce a setuid file. The
    /// fs plugin does run as an ordinary user here, so the observable
    /// must be the mode it ASKS for, not what the kernel later
    /// normalises.
    #[test]
    fn an_inherited_mode_drops_privilege_bits() {
        // Calls the function `place_atomic` calls, so the policy under
        // test is the shipped one rather than a copy of it.
        let raw = rustix::fs::Mode::from_raw_mode(0o104755);
        assert_eq!(
            inheritable_mode(raw).bits(),
            0o755,
            "setuid and sticky do not survive into the replacement"
        );
        // Permission bits themselves are preserved.
        for want in [0o755u32, 0o600, 0o644, 0o700] {
            let raw = rustix::fs::Mode::from_raw_mode(want | 0o104000);
            assert_eq!(
                inheritable_mode(raw).bits(),
                want,
                "permissions survive: {want:o}"
            );
        }
    }
}
