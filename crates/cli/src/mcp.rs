//! `wisp mcp probe` — handshake plus capability listing against one
//! stdio MCP server the operator names, with an optional single tool
//! call. Read-only by default: without `--call` nothing is invoked.
//!
//! The probe speaks the same `McpClient` path the session loop uses,
//! so a green probe means the server negotiates the way Wisp needs.
//! Anything the probe cannot do (a refused handshake, a missing tool)
//! fails loudly with the reason — a probe that exits 0 always
//! negotiated, listed, and (with `--call`) invoked successfully.

use std::path::{Path, PathBuf};

/// One parsed `wisp mcp probe` invocation.
pub struct ProbeArgs {
    /// Server binary (absolute, like every spawned path Wisp runs).
    pub binary: PathBuf,
    /// Verbatim server arguments (no shell).
    pub args: Vec<String>,
    /// Optional single tool call: bare server-side name plus JSON args.
    pub call: Option<(String, String)>,
}

/// Parses `probe [--call <tool> [--args <json>]] -- <binary> [args...]`.
///
/// The `--` separator is required: without it a server flag could be
/// mistaken for a probe flag, and a probe flag for a server argument.
/// Anything else is a usage error, never a guessed invocation.
pub fn parse_probe(argv: Vec<String>) -> Result<ProbeArgs, String> {
    let mut call: Option<String> = None;
    let mut call_args = "{}".to_string();
    let mut rest = argv.as_slice();
    while let Some((flag, tail)) = rest.split_first() {
        if flag == "--" {
            rest = tail;
            break;
        }
        match flag.as_str() {
            "--call" => {
                let Some((name, next)) = tail.split_first() else {
                    return Err("--call needs a tool name".to_string());
                };
                call = Some(name.clone());
                rest = next;
            }
            "--args" => {
                if call.is_none() {
                    return Err("--args needs --call first".to_string());
                }
                let Some((json, next)) = tail.split_first() else {
                    return Err("--args needs a JSON argument".to_string());
                };
                call_args = json.clone();
                rest = next;
            }
            _ => return Err(format!("unexpected {flag:?} before --")),
        }
    }
    let Some((binary, args)) = rest.split_first() else {
        return Err("probe needs `-- <binary> [args...]`".to_string());
    };
    let binary = PathBuf::from(binary);
    if !binary.is_absolute() {
        return Err(format!(
            "server binary must be absolute, got {} (the host never searches PATH)",
            binary.display()
        ));
    }
    Ok(ProbeArgs {
        binary,
        args: args.to_vec(),
        call: call.map(|name| (name, call_args)),
    })
}

/// Runs the probe, returning the printable report or the failure
/// reason. Every failure names the step that failed (spawn,
/// handshake, list, call) so a red probe is diagnosable.
pub fn probe(
    server: &str,
    binary: &Path,
    args: &[String],
    call: Option<(&str, &str)>,
) -> Result<String, String> {
    let argv: Vec<&str> = args.iter().map(String::as_str).collect();
    let binary_str = binary
        .to_str()
        .ok_or_else(|| format!("server binary is not UTF-8: {}", binary.display()))?;
    let mut client = mcps::McpClient::spawn_stdio(server, binary_str, &argv, Default::default())
        .map_err(|error| format!("spawn {}: {error}", binary.display()))?;
    let caps = client
        .negotiate()
        .map_err(|error| format!("handshake with {server}: {error}"))?;
    let mut out = format!(
        "mcp: {server} negotiated (tools={} resources={} prompts={} skills={})",
        caps.tools as u8, caps.resources as u8, caps.prompts as u8, caps.skills as u8
    );
    let mut listed_tools: Vec<mcps::McpTool> = Vec::new();
    if caps.tools {
        let tools = client
            .list_tools()
            .map_err(|error| format!("tools/list on {server}: {error}"))?;
        for tool in &tools {
            let mapped = mcps::mapped_name(server, &tool.name);
            if tool.description.is_empty() {
                out.push_str(&format!("\ntool {mapped}"));
            } else {
                out.push_str(&format!("\ntool {mapped} — {}", tool.description));
            }
        }
        listed_tools = tools;
    }
    if caps.resources {
        let resources = client
            .list_resources()
            .map_err(|error| format!("resources/list on {server}: {error}"))?;
        for resource in &resources {
            out.push_str(&format!("\nresource {} — {}", resource.uri, resource.name));
        }
    }
    if caps.prompts {
        let prompts = client
            .list_prompts()
            .map_err(|error| format!("prompts/list on {server}: {error}"))?;
        for prompt in &prompts {
            out.push_str(&format!(
                "\nprompt {} — {}",
                prompt.name, prompt.description
            ));
        }
    }
    if caps.skills {
        let skills = client
            .list_skills()
            .map_err(|error| format!("skills/list on {server}: {error}"))?;
        for skill in &skills {
            out.push_str(&format!("\nskill {} — {}", skill.uri, skill.description));
        }
    }
    if let Some((name, params)) = call {
        let mapped = mcps::mapped_name(server, name);
        // Every supported entry point checks policy before calling a
        // tool: the probe catalog mirrors the session's MCP catalog and
        // the configured exact denials apply before `tools/call`.
        let catalog = crate::session::mcp_catalog_for_tools(&[(server, listed_tools.as_slice())])
            .map_err(|error| format!("call {mapped}: policy catalog: {error}"))?;
        let (hard_denies, legacy_notice) = crate::authority::hard_deny_tools_from_files(
            &config::default_config_path(),
            &config::default_project_config_path(),
        )
        .map_err(|error| format!("call {mapped}: policy config: {error}"))?;
        if let Some(notice) = legacy_notice {
            eprintln!("{notice}");
        }
        let mut gate = pluginapi::approval::ApprovalGate::headless(
            catalog,
            pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow),
        );
        gate.add_hard_denies(hard_denies);
        if let Err(error) = gate.check(&mapped, params.as_bytes()) {
            return Err(format!("call {mapped}: policy refused: {error}"));
        }
        let raw = client
            .execute(&mapped, params)
            .map_err(|error| format!("call {mapped}: {error}"))?;
        out.push_str(&format!(
            "\ncall {mapped} => {}",
            String::from_utf8_lossy(&raw)
        ));
    }
    Ok(out)
}

/// Argv entry point: prints the report and exits 0, or prints the
/// reason and exits 1 (usage errors exit 2 through the caller).
/// The `probe` verb rides in `argv` the way `run` does for
/// `wisp eval run`; anything else is a usage error.
pub fn run(argv: Vec<String>) -> ! {
    let mut argv = argv;
    if argv.first().map(String::as_str) != Some("probe") {
        eprintln!("wisp mcp probe: expected the `probe` verb");
        eprintln!("usage: wisp mcp probe [--call <tool> [--args <json>]] -- <binary> [args...]");
        std::process::exit(2);
    }
    argv.remove(0);
    match parse_probe(argv) {
        Err(error) => {
            eprintln!("wisp mcp probe: {error}");
            eprintln!(
                "usage: wisp mcp probe [--call <tool> [--args <json>]] -- <binary> [args...]"
            );
            std::process::exit(2);
        }
        Ok(parsed) => {
            let server = parsed
                .binary
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or("mcp");
            let call = parsed
                .call
                .as_ref()
                .map(|(name, params)| (name.as_str(), params.as_str()));
            match probe(server, &parsed.binary, &parsed.args, call) {
                Ok(report) => {
                    println!("{report}");
                    std::process::exit(0);
                }
                Err(error) => {
                    eprintln!("wisp mcp probe failed: {error}");
                    std::process::exit(1);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_probe_requires_the_separator_and_an_absolute_binary() {
        assert!(parse_probe(vec![]).is_err());
        assert!(parse_probe(vec!["--".to_string()]).is_err());
        assert!(parse_probe(vec!["probe".to_string()]).is_err());
        // A bare relative binary is refused, not resolved.
        let parsed = parse_probe(vec!["--".to_string(), "rel/bin".to_string()]);
        assert!(parsed.is_err(), "relative binary must fail");
        // Flags after `--` belong to the server, not the probe.
        let parsed = parse_probe(vec![
            "--".to_string(),
            "/bin/fx".to_string(),
            "--call".to_string(),
        ])
        .expect("parses");
        assert_eq!(parsed.args, vec!["--call".to_string()]);
        assert!(parsed.call.is_none());
        // --args without --call is a usage error.
        assert!(parse_probe(vec![
            "--args".to_string(),
            "{}".to_string(),
            "--".to_string(),
            "/bin/fx".to_string(),
        ])
        .is_err());
    }

    #[test]
    fn parse_probe_takes_an_optional_call_with_json_args() {
        let parsed = parse_probe(vec![
            "--call".to_string(),
            "echo".to_string(),
            "--args".to_string(),
            "{\"text\":\"hi\"}".to_string(),
            "--".to_string(),
            "/bin/fx".to_string(),
            "good".to_string(),
        ])
        .expect("parses");
        assert_eq!(parsed.binary, PathBuf::from("/bin/fx"));
        assert_eq!(parsed.args, vec!["good".to_string()]);
        assert_eq!(
            parsed.call,
            Some(("echo".to_string(), "{\"text\":\"hi\"}".to_string()))
        );
    }

    #[test]
    fn probe_names_the_step_that_failed() {
        // Nothing spawns here, so the failure must name the spawn step
        // rather than some later one.
        let error = probe("missing", Path::new("/nonexistent/fixture-mcp"), &[], None)
            .expect_err("missing binary fails");
        assert!(error.starts_with("spawn "), "spawn step named: {error}");
    }
}
