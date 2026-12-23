/// What an external editor handover came to: the rewritten draft,
/// or the draft kept as-is with the one notice line the operator
/// sees.
pub(crate) enum EditOutcome {
    Rewrote(String),
    Kept(String),
}

/// Hands the draft to `$VISUAL`/`$EDITOR` and reads it back.
///
/// `$VISUAL` wins, `$EDITOR` is the fallback, empties are
/// skipped; the value splits on whitespace (the `git` convention,
/// so `code --wait` works) with the draft file appended last.
/// The caller supplies the terminal handoff around the child process.
pub(crate) fn edit(
    current: &str,
    run: impl FnOnce(&mut std::process::Command) -> std::io::Result<std::process::ExitStatus>,
) -> EditOutcome {
    let configured = std::env::var_os("VISUAL")
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var_os("EDITOR").filter(|value| !value.is_empty()));
    let Some(configured) = configured else {
        return EditOutcome::Kept(
            "no editor configured: set $VISUAL or $EDITOR to edit the draft outside the line"
                .to_string(),
        );
    };
    let Some(command) = configured.to_str() else {
        return EditOutcome::Kept(
            "the editor name is not valid UTF-8: fix $VISUAL or $EDITOR".to_string(),
        );
    };
    let mut words = command.split_whitespace();
    let Some(binary) = words.next() else {
        return EditOutcome::Kept(
            "no editor configured: set $VISUAL or $EDITOR to edit the draft outside the line"
                .to_string(),
        );
    };

    // One directory per handover, owner-only: the draft can hold
    // a pasted secret, and the file lives exactly as long as the
    // editor runs. `prompt.md` names the shape for editors that
    // pick a mode from the extension.
    static EDIT_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let mut dir = std::path::PathBuf::new();
    let mut placed = false;
    for _ in 0..16 {
        let attempt = EDIT_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|span| span.as_nanos())
            .unwrap_or(0);
        dir = std::env::temp_dir().join(format!(
            "wisp-edit-{}-{nanos}-{attempt}",
            std::process::id()
        ));
        match builder.create(&dir) {
            Ok(()) => {
                placed = true;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return EditOutcome::Kept(format!("cannot stage the draft for editing: {error}"));
            }
        }
    }
    if !placed {
        return EditOutcome::Kept(
            "cannot stage the draft for editing: temp dir collision".to_string(),
        );
    }
    struct EditGuard(std::path::PathBuf);
    impl Drop for EditGuard {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
        }
    }
    let _guard = EditGuard(dir.clone());
    let file = dir.join("prompt.md");
    if std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&file)
        .and_then(|mut handle| {
            use std::io::Write;
            handle.write_all(current.as_bytes())
        })
        .is_err()
    {
        return EditOutcome::Kept(
            "cannot stage the draft for editing: prompt file unwritable".to_string(),
        );
    }

    let mut command = std::process::Command::new(binary);
    command.args(words).arg(&file);
    let status = run(&mut command);
    let status = match status {
        Ok(status) => status,
        Err(error) => {
            return EditOutcome::Kept(format!("cannot run the editor ({binary}): {error}"));
        }
    };
    if !status.success() {
        #[cfg(unix)]
        if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
            return EditOutcome::Kept(format!("editor killed by signal {signal}: draft kept"));
        }
        return match status.code() {
            Some(code) => EditOutcome::Kept(format!("editor failed (exit {code}): draft kept")),
            None => EditOutcome::Kept("editor failed: draft kept".to_string()),
        };
    }
    let rewritten = match std::fs::read(&file) {
        Ok(bytes) => bytes,
        Err(error) => {
            return EditOutcome::Kept(format!(
                "editor left no readable file ({error}): draft kept"
            ));
        }
    };
    let Ok(text) = String::from_utf8(rewritten) else {
        return EditOutcome::Kept("editor wrote non-UTF-8: draft kept".to_string());
    };
    // Editors terminate the file; the draft is not a file.
    let text = text.trim_end_matches(['\r', '\n']).to_string();
    EditOutcome::Rewrote(text)
}
