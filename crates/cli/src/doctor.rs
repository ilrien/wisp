//! Local startup checks for sessions that cannot open.

use config::{Config, ConfigError, LayerKind};
use corelib::{lock::LockError, lock::SessionLock, segments::LockedSegmentWriter};
use std::io::{self, IsTerminal as _};
use std::path::{Path, PathBuf};

pub(crate) const USAGE: &str =
    "wisp doctor [--session-root <path>] [--format text|json] [--require-terminal]";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Status {
    Ok,
    Note,
    Error,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Note => "note",
            Self::Error => "error",
        }
    }
}

struct Check {
    id: String,
    status: Status,
    path: Option<PathBuf>,
    detail: String,
}

fn check(
    id: impl Into<String>,
    status: Status,
    path: Option<PathBuf>,
    detail: impl Into<String>,
) -> Check {
    Check {
        id: id.into(),
        status,
        path,
        detail: detail.into(),
    }
}

pub(crate) fn run(args: &[String]) -> i32 {
    let mut args = args.iter().map(String::as_str);
    let mut root = None;
    let mut format = None;
    let mut require_terminal = false;
    while let Some(arg) = args.next() {
        match arg {
            "-h" | "--help" => {
                println!("usage: {USAGE}");
                return 0;
            }
            "--session-root" if root.is_none() => {
                root = args
                    .next()
                    .filter(|value| !value.is_empty() && !value.starts_with('-'));
                if root.is_none() {
                    return usage();
                }
            }
            "--format" if format.is_none() => match args.next() {
                Some(value @ ("text" | "json")) => format = Some(value),
                _ => return usage(),
            },
            "--require-terminal" if !require_terminal => require_terminal = true,
            _ => return usage(),
        }
    }
    let mut rows = Vec::new();
    check_config(&mut rows);
    rows.push(check_credentials(false));
    check_loadout(&mut rows);
    check_session_root(Path::new(root.unwrap_or(".wisp-chat")), &mut rows);
    rows.push(check_terminal(require_terminal));
    let ready = !rows.iter().any(|check| check.status == Status::Error);
    if format == Some("json") {
        let checks = rows
            .iter()
            .map(|row| {
                format!(
                    r#"{{"id":{},"status":"{}","path":{},"detail":{}}}"#,
                    provider::esc(&row.id),
                    row.status.as_str(),
                    row.path
                        .as_deref()
                        .map(|path| provider::esc(&path.to_string_lossy()))
                        .unwrap_or_else(|| "null".into()),
                    provider::esc(&row.detail)
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        println!(r#"{{"schema":"eve/doctor-v0","ok":{ready},"checks":[{checks}]}}"#);
    } else {
        println!("wisp doctor {}", env!("CARGO_PKG_VERSION"));
        for row in rows {
            let path = row
                .path
                .as_deref()
                .map(|path| format!(" {}", provider::esc(&path.to_string_lossy())))
                .unwrap_or_default();
            println!(
                "{} {}{path}  {}",
                row.status.as_str(),
                row.id,
                crate::plain::printable(&row.detail)
            );
        }
    }
    i32::from(!ready)
}

fn usage() -> i32 {
    eprintln!("usage: {USAGE}");
    2
}

fn check_config(rows: &mut Vec<Check>) {
    let mut config = Config::default();
    let mut loaded = true;
    for (id, path, kind) in [
        (
            "user-config",
            config::default_config_path(),
            LayerKind::User,
        ),
        (
            "project-config",
            config::default_project_config_path(),
            LayerKind::Project,
        ),
    ] {
        let present = path.exists();
        match config.load(&path, kind) {
            Ok(()) => rows.push(check(
                id,
                Status::Ok,
                Some(path),
                if present {
                    "File loaded."
                } else {
                    "Defaults apply."
                },
            )),
            Err(error) => {
                loaded = false;
                rows.push(check(id, Status::Error, Some(path), config_error(&error)));
            }
        }
    }
    if loaded {
        if let Err(error) = config
            .denied_tools()
            .and_then(|_| config.hooks())
            .and_then(|_| config.builtin_tools().map(|_| ()))
            .and_then(|_| config.user_plugin_settings())
        {
            let path = match &error {
                ConfigError::InvalidValue { path, .. } => Some(path.clone()),
                _ => None,
            };
            rows.push(check(
                "config-values",
                Status::Error,
                path,
                config_error(&error),
            ));
        }
    }
}

// Report the line and failure category without echoing keys or values from a file.
fn config_error(error: &ConfigError) -> String {
    match error {
        ConfigError::MalformedLine { line, .. } => {
            format!("Line {line} needs a section.key = value entry.")
        }
        ConfigError::DuplicateKey { line, .. } => format!("Line {line} repeats a key."),
        ConfigError::UnknownKey { line, .. } => format!(
            "Line {line} contains an unsupported key. Keep secret values in the credential store."
        ),
        ConfigError::InvalidValue {
            line: Some(line), ..
        } => {
            format!("Line {line} contains an invalid setting. Check its documented format.")
        }
        ConfigError::UnsafePermissions { .. } => {
            "Restrict the file to its owner (chmod 600).".into()
        }
        ConfigError::TooLarge { .. } => "The config file exceeds the size limit.".into(),
        ConfigError::Io { .. } => "Wisp could not read a regular config file at this path.".into(),
        _ => "A startup setting is invalid. Check the documented configuration.".into(),
    }
}

pub(crate) fn session_config_lines() -> Vec<String> {
    let mut rows = Vec::new();
    check_config(&mut rows);
    rows.push(check_credentials(true));
    rows.into_iter()
        .map(|row| {
            let label = row.id.replace('-', " ");
            let path = row
                .path
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            let state = if row.status == Status::Error {
                "invalid. "
            } else {
                ""
            };
            format!("  {label}: {path} ({state}{})", row.detail)
        })
        .collect()
}

fn check_credentials(show_names: bool) -> Check {
    let id = "credentials";
    let Ok(path) = config::credentials::default_path() else {
        return check(
            id,
            Status::Error,
            None,
            "Set HOME or WISP_CREDENTIALS_FILE.",
        );
    };
    match std::fs::metadata(&path) {
        Ok(meta) if !meta.is_file() || meta.len() > 1 << 20 => {
            return check(
                id,
                Status::Error,
                Some(path),
                "Use a regular credential file of at most 1 MiB.",
            );
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return check(
                id,
                Status::Error,
                Some(path),
                "Wisp could not inspect the credential file.",
            );
        }
        _ => {}
    }
    let entries = match config::credentials::load_file(&path) {
        Ok(entries) => entries,
        Err(error) => return check(id, Status::Error, Some(path), error.to_string()),
    };
    let mut names = config::credentials::list_providers(&entries);
    names.extend(config::credentials::env_providers());
    names.extend(crate::external_auth::providers());
    names.extend(
        config::credentials::keyless_providers(&entries)
            .into_iter()
            .filter(|name| provider::key_optional(name)),
    );
    names.sort_unstable();
    names.dedup();
    if names.is_empty() {
        check(
            id,
            Status::Note,
            Some(path),
            "Use /login in wisp to connect a model.",
        )
    } else {
        check(
            id,
            Status::Ok,
            Some(path),
            format!(
                "Configured providers: {}. Use wisp auth check to verify authentication.",
                if show_names {
                    names.join(", ")
                } else {
                    names.len().to_string()
                }
            ),
        )
    }
}

fn check_loadout(rows: &mut Vec<Check>) {
    match crate::loadout::resolve_git_binary() {
        Ok(path) => rows.push(check("git", Status::Ok, Some(path), "Executable found.")),
        Err(error) => rows.push(check("git", Status::Error, None, error)),
    }
    let bin_dir = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf));
    match crate::plugin::load_default_loadout() {
        Ok(loadout) => {
            for member in loadout
                .members
                .iter()
                .filter(|member| member.kind == "subprocess")
            {
                let id = format!("tool-{}", member.name);
                let binary = member.binary.as_deref().unwrap_or_default();
                match crate::loadout::resolve_member_binary(&member.name, binary) {
                    Ok(path) => rows.push(check(id, Status::Ok, Some(path), "Executable found.")),
                    Err(error) => rows.push(check(
                        id,
                        Status::Error,
                        bin_dir.as_deref().map(|dir| dir.join(binary)),
                        format!("{error}. Reinstall the full coding loadout."),
                    )),
                }
            }
        }
        Err(error) => rows.push(check("loadout", Status::Error, None, error)),
    }
}

fn check_session_root(root: &Path, rows: &mut Vec<Check>) {
    let root_status = match std::fs::metadata(root) {
        Ok(metadata) if metadata.is_dir() => (Status::Ok, "Directory exists."),
        Ok(_) => (Status::Error, "Choose a session directory."),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            (Status::Ok, "No session has been created at this path.")
        }
        Err(_) => (
            Status::Error,
            "Wisp could not inspect the session directory.",
        ),
    };
    rows.push(check(
        "session-root",
        root_status.0,
        Some(root.to_path_buf()),
        root_status.1,
    ));
    if root_status.0 == Status::Error {
        return;
    }
    for (id, subdir) in [("session-lock", "segments"), ("goal-lock", "goals")] {
        let journal = root.join(subdir);
        match std::fs::metadata(&journal) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => {
                rows.push(check(
                    id,
                    Status::Error,
                    Some(journal),
                    "Wisp needs an accessible directory for this journal.",
                ));
                continue;
            }
        }
        let path = LockedSegmentWriter::lock_path(&journal);
        let (status, detail) = match SessionLock::check_available(&path) {
            Ok(()) => (Status::Ok, "No active writer.".to_string()),
            Err(LockError::Held(_)) => (
                Status::Error,
                "An active writer holds this lock. Close the other session or choose a separate root."
                    .to_string(),
            ),
            Err(error) => (Status::Error, error.to_string()),
        };
        rows.push(check(id, status, Some(path), detail));
    }
}

fn check_terminal(required: bool) -> Check {
    let (status, detail) = if !cfg!(feature = "tui") {
        (Status::Note, "This build uses the line interface.")
    } else if io::stdin().is_terminal() && io::stdout().is_terminal() {
        (Status::Ok, "Standard input and output are terminals.")
    } else {
        (
            Status::Note,
            "Fullscreen needs a terminal on both streams. Use wisp chat or wisp exec for pipes.",
        )
    };
    let status = if required && status == Status::Note {
        Status::Error
    } else {
        status
    };
    check("terminal", status, None, detail)
}
