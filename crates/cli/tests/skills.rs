//! CLI proof for the local, offline skills install/catalog path.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn scratch() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "eve64-cli-skills-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("scratch");
    path
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_wisp"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("wisp runs")
}

#[test]
fn local_install_enters_the_cli_catalog_without_network() {
    let dir = scratch();
    let source = dir.join("hello-source");
    let install_root = dir.join("skills");
    std::fs::create_dir_all(&source).expect("source");
    std::fs::write(
        source.join("SKILL.md"),
        "---\nname: hello\ndescription: Local hello skill\ntools:\n  - greet\n---\nSay hello.\n",
    )
    .expect("manifest");

    let source_arg = source.to_str().expect("source path");
    let root_arg = install_root.to_str().expect("install path");
    let installed = run(&dir, &["skills", "install", source_arg, root_arg]);
    assert!(
        installed.status.success(),
        "install failed: {}",
        String::from_utf8_lossy(&installed.stderr)
    );
    let stdout = String::from_utf8_lossy(&installed.stdout);
    assert!(stdout.contains("installed skill hello"), "{stdout}");
    assert!(stdout.contains("tool skill/hello/greet"), "{stdout}");

    let listed = run(&dir, &["skills", "list", root_arg]);
    assert!(
        listed.status.success(),
        "list failed: {}",
        String::from_utf8_lossy(&listed.stderr)
    );
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("hello\tskill/hello/greet"),
        "{}",
        String::from_utf8_lossy(&listed.stdout)
    );
}
