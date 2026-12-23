## Findings (5)
### [HIGH] [FIX] prebuilt tar extraction permits archive symlink/hardlink redirection
- Location: crates/wisp-install/src/lib.rs:1370-1397
- Evidence:
  ```
  let listing = self.run_tar(name, tar_binary, &["-tzf", &tarball_str])?;
  ...
  if line.starts_with('/') || clean_relpath(stripped).is_none() {
  ...
  self.run_tar(
      name,
      tar_binary,
      &["-xzf", &tarball_str, "-C", &scratch_str],
  )?;
  ```
- Why it matters: The code validates only printed names, not tar member types or link targets. A checksum-valid archive can therefore materialize a symlink/hardlink and later manifest-named files can resolve outside the scratch directory; this is an archive extraction path boundary, not merely malformed-name rejection.
- Suggested change: Extract with a type-aware archive reader or a hardened tar mode that refuses links/devices/FIFOs and enforces every member remains under the scratch root; then reject any extracted non-regular file before manifest parsing.

### [HIGH] [FIX] cargo build source copy follows symlinks and recursively copies outside trees
- Location: crates/wisp-install/src/lib.rs:714-733
- Evidence:
  ```
  if path.is_dir() {
      if file_name == "target" {
          continue;
      }
      copy_dir(&path, &dest.join(file_name))?;
  } else {
      fs::copy(&path, dest.join(file_name))?;
  }
  ```
- Why it matters: `Path::is_dir()` and `fs::copy` follow symlinks. An explicitly selected but untrusted cargo project can point at a symlinked directory/file outside the project, causing the build scratch to ingest arbitrary local data and potentially recurse indefinitely; the later manifest hashes do not constrain the copied source tree.
- Suggested change: Walk with `symlink_metadata`, reject symlinks/special files and parent-component escapes, and impose a bounded recursive copy budget before invoking cargo.

### [MEDIUM] [FIX] provider HTTP header parser accepts ambiguous/conflicting framing
- Location: crates/wisp-provider/src/openai.rs:427-449
- Evidence:
  ```
  if let Some(value) = lower.strip_prefix("transfer-encoding:") {
      if value.contains("chunked") {
          chunked = true;
      }
  } else if let Some(value) = lower.strip_prefix("content-length:") {
      let n: usize = value.trim().parse()
          .map_err(|_| transport("bad content-length"))?;
      content_length = Some(n);
  }
  ```
- Why it matters: A response can contain duplicate or conflicting `Content-Length` values and both `Transfer-Encoding: chunked` plus `Content-Length`; the last length wins and chunking is selected by substring. This creates request/response framing ambiguity and can make the adapter consume attacker-chosen bytes as a body.
- Suggested change: Parse headers structurally, reject duplicate singleton headers and TE+CL combinations, and require an exact supported transfer-coding token.

### [MEDIUM] [FIX] MCP HTTP path is interpolated without rejecting CR/LF/control bytes
- Location: crates/wisp-mcp/src/http.rs:23-64, 110-119
- Evidence:
  ```
  Ok(Target {
      host: host.to_string(),
      port,
      path,
  })
  ...
  let mut request = format!(
      "POST {} HTTP/1.1\r\nhost: {}:{}\r\n...",
      self.target.path, self.target.host, self.target.port, line.len()
  );
  ```
- Why it matters: Unlike the provider URL parser, `parse_target` never checks the path for whitespace/control bytes. A configured `http://host/path\r\n...` base URL can inject additional HTTP request lines/headers into every POST and notification.
- Suggested change: Reject bytes `<= 0x20` and `0x7f` in the path (and validate host/port components) before constructing requests; add an injection regression test.

### [LOW] [FIX] skill bounded reads trust a pre-read size check (TOCTOU)
- Location: crates/wisp-skills/src/lib.rs:1572-1590
- Evidence:
  ```
  if metadata.len() > limit as u64 {
      return Err(SkillError::TooLarge { ... });
  }
  fs::read(path).map_err(|error| io_error(path, error))
  ```
- Why it matters: A skill file can be replaced or grow after `symlink_metadata` and before `fs::read`; the subsequent whole-file allocation is no longer bounded by the advertised cap. This permits a malicious/concurrent skill source to force oversized allocation despite the 64 KiB/16 KiB limits.
- Suggested change: Open once, use `File::take(limit+1)` (or a bounded reader), read incrementally, and reject a read exceeding the cap.

## Checked and found clean
- `crates/wisp-plugin-sdk/src/lib.rs:68-94, 350-484`: strict nested duplicate/trailing JSON rejection, handshake ordering, token-bounded ids/methods, canonical base64.
- `crates/wisp-plugin-wasm/src/lib.rs:247-315, 394-454`: finite instantiation/call fuel, epoch deadlines, pre-entry parameter cap, result cap, memory/table limiter and bounded host log.
- `crates/wisp-skills/src/lib.rs:671-729, 751-799`: explicit-root/skill ancestor symlink refusal, normal relative resource checks, file/byte caps, and no-follow install discovery.
- `crates/wisp-bash/src/lib.rs:438-475`: `/bin/sh -c` child is put in its own process group; timeout and saturation target the group, with output caps.
- `crates/wisp-provider-host/src/wire.rs:281-365, 912-918`: exact event key sets, flat-value parsing, exact cancel acknowledgement.
- `crates/wisp-conformance/src/lib.rs:262-295, 785-918`: absolute target gate, fresh child per check, bounded config, strict provider event-kind parser and exact cancel ack.
- `docs/design/plugin-protocol-v0.md:49-57` and scoped crate docs: subprocess authority/ambient execution is explicitly not represented as a sandbox; WASM import boundary and budgets are stated as deny-by-default.

## BLOCKERS
none
