//! Export publication: a published transcript is private to its owner.
use std::io::Write as _;

/// An export carries tool output and provider material, so it is
/// created 0600, like the credential store: a transcript left with
/// the process umask is readable by every user on the host. The
/// published file is a hard link to the temp file, so the temp's
/// mode is the published mode.
#[test]
fn a_published_export_is_private_to_its_owner() {
    let dir = std::env::temp_dir().join(format!(
        "wisp-export-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("export.json");
    corelib::export::publish_export(&out, |writer, _temp| {
        writer
            .write_all(b"{\"records\":[]}\n")
            .map_err(|error| corelib::export::ExportError::Io {
                path: out.clone(),
                message: error.to_string(),
            })
    })
    .expect("the export publishes");
    assert!(out.exists(), "the export is published");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&out).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "the published export is readable by its owner only"
        );
    }
}
