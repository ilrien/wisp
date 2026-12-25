//! Sandbox scope table (RD-27): the boundaries of supported sandbox
//! paths, driven through `wisp exec --sandbox workspace|read-only|off`
//! at the CLI boundary. One row per path shape: inside relative,
//! inside absolute, a normalized `sub/../inside` stay-in apply, while
//! a `../` escape, an absolute outside path, a symlink escape, a
//! hardlink alias, and a directory target each refuse with their own
//! word and leave the outside target untouched. `off` permits an
//! outside edit; `read-only` refuses edit and shell before dispatch;
//! the workspace shell cannot write through the read-only project bind.

use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn run(dir: &Path, args: &[&str]) -> std::process::Output {
    Command::new(wisp())
        .arg("exec")
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", dir.join("home"))
        .env("WISP_CONFIG_FILE", dir.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            dir.join("missing-project-config"),
        )
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .output()
        .expect("wisp runs")
}

#[test]
fn workspace_edit_scope_table_refuses_every_escape_shape() {
    #[cfg(unix)]
    use std::os::unix::fs::symlink;
    let dir = std::env::temp_dir().join(format!(
        "wisp-sandbox-scope-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    std::fs::create_dir_all(dir.join("sub")).expect("sub");
    let inside = dir.join("inside.txt");
    std::fs::write(&inside, "aaa\n").expect("inside");
    let outside = dir
        .parent()
        .unwrap()
        .join(format!("wisp-scope-outside-{}", std::process::id()));
    std::fs::write(&outside, "ooo\n").expect("outside");
    let outside_abs = dir
        .parent()
        .unwrap()
        .join(format!("wisp-scope-outside-abs-{}", std::process::id()));
    std::fs::write(&outside_abs, "abs\n").expect("outside abs");
    #[cfg(unix)]
    let link = dir.join("escape-link.txt");
    #[cfg(unix)]
    symlink(&outside, &link).expect("escape symlink");
    #[cfg(unix)]
    {
        let hard_source = dir
            .parent()
            .unwrap()
            .join(format!("wisp-scope-hard-source-{}", std::process::id()));
        std::fs::write(&hard_source, "source\n").expect("hard source");
        let hard_alias = dir.join("hard-alias.txt");
        std::fs::hard_link(&hard_source, &hard_alias).expect("hardlink");
    }
    let directory = dir.join("sub");

    let root = dir.join("sess");
    let edit = |path: &str| {
        run(
            &dir,
            &[
                root.to_str().expect("root"),
                "--sandbox",
                "workspace",
                "--",
                &format!("/edit {path} :: aaa :: bbb"),
            ],
        )
    };

    let out = edit("inside.txt");
    assert_eq!(
        std::fs::read_to_string(&inside).unwrap_or_default(),
        "bbb\n",
        "inside relative edit applies: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(&inside, "aaa\n").expect("reset");

    let _out = edit(&inside.display().to_string());
    assert_eq!(
        std::fs::read_to_string(&inside).unwrap_or_default(),
        "bbb\n",
        "inside absolute edit applies"
    );
    std::fs::write(&inside, "aaa\n").expect("reset");

    let out = edit("sub/../inside.txt");
    assert_eq!(
        std::fs::read_to_string(&inside).unwrap_or_default(),
        "bbb\n",
        "a normalized sub/../inside stays inside: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::write(&inside, "aaa\n").expect("reset");

    let name = outside.file_name().unwrap().to_string_lossy().to_string();
    let escape_parent = edit(&format!("../{}", name));
    let text = String::from_utf8_lossy(&escape_parent.stderr);
    assert!(text.contains("escapes"), "../ escape refused: {text}");
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap_or_default(),
        "ooo\n",
        "the outside target is untouched"
    );

    let escape_absolute = edit(&outside_abs.display().to_string());
    let text = String::from_utf8_lossy(&escape_absolute.stderr);
    assert!(text.contains("escapes"), "absolute outside refused: {text}");
    assert_eq!(
        std::fs::read_to_string(&outside_abs).unwrap_or_default(),
        "abs\n",
        "untouched"
    );

    #[cfg(unix)]
    {
        let symlink_edit = edit(&link.display().to_string());
        let text = String::from_utf8_lossy(&symlink_edit.stderr);
        assert!(text.contains("escapes"), "symlink escape refused: {text}");
        assert_eq!(
            std::fs::read_to_string(&outside).unwrap_or_default(),
            "ooo\n",
            "the symlink target is untouched"
        );
        let hardlink_edit = edit(&dir.join("hard-alias.txt").display().to_string());
        let text = String::from_utf8_lossy(&hardlink_edit.stderr);
        assert!(text.contains("hardlink"), "hardlink alias refused: {text}");
        let hard_source = dir
            .parent()
            .unwrap()
            .join(format!("wisp-scope-hard-source-{}", std::process::id()));
        assert_eq!(
            std::fs::read_to_string(&hard_source).unwrap_or_default(),
            "source\n",
            "the hardlinked outside file is untouched"
        );
    }

    let directory_edit = edit(&directory.display().to_string());
    let text = String::from_utf8_lossy(&directory_edit.stderr);
    assert!(
        text.contains("is a directory"),
        "directory target refused: {text}"
    );

    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_file(&outside_abs);
    #[cfg(unix)]
    {
        let hard_source = dir
            .parent()
            .unwrap()
            .join(format!("wisp-scope-hard-source-{}", std::process::id()));
        let _ = std::fs::remove_file(&hard_source);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_refuses_edit_and_shell_before_dispatch_and_off_permits_outside() {
    let dir = std::env::temp_dir().join(format!(
        "wisp-sandbox-readonly-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    let inside = dir.join("inside.txt");
    std::fs::write(&inside, "aaa\n").expect("inside");
    let outside = dir
        .parent()
        .unwrap()
        .join(format!("wisp-readonly-outside-{}", std::process::id()));
    std::fs::write(&outside, "ooo\n").expect("outside");
    let root = dir.join("sess");

    let read_only_edit = run(
        &dir,
        &[
            root.to_str().expect("root"),
            "--sandbox",
            "read-only",
            "--",
            &format!("/edit {} :: aaa :: bbb", inside.display()),
        ],
    );
    let text = String::from_utf8_lossy(&read_only_edit.stderr);
    assert!(
        text.contains("edits disabled"),
        "read-only refuses edit: {text}"
    );
    assert_eq!(
        std::fs::read_to_string(&inside).unwrap_or_default(),
        "aaa\n",
        "the edit never ran"
    );

    let read_only_shell = run(
        &dir,
        &[
            root.to_str().expect("root"),
            "--sandbox",
            "read-only",
            "--",
            "!echo hi",
        ],
    );
    let text = String::from_utf8_lossy(&read_only_shell.stderr);
    assert!(
        text.contains("shell escapes disabled"),
        "read-only refuses shell: {text}"
    );
    assert!(
        !String::from_utf8_lossy(&read_only_shell.stdout).contains("hi"),
        "the shell never ran"
    );

    let off_edit = run(
        &dir,
        &[
            root.to_str().expect("root"),
            "--sandbox",
            "off",
            "--",
            &format!("/edit {} :: ooo :: ppp", outside.display()),
        ],
    );
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap_or_default(),
        "ppp\n",
        "off permits an outside edit: {}",
        String::from_utf8_lossy(&off_edit.stderr)
    );

    let _ = std::fs::remove_file(&outside);
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn workspace_shell_cannot_write_through_the_read_only_project_bind() {
    let dir = std::env::temp_dir().join(format!(
        "wisp-sandbox-bind-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    let inside = dir.join("inside.txt");
    std::fs::write(&inside, "aaa\n").expect("inside");
    let root = dir.join("sess");
    let out = run(
        &dir,
        &[
            root.to_str().expect("root"),
            "--sandbox",
            "workspace",
            "--",
            "!printf changed > /workspace/inside.txt",
        ],
    );
    assert_eq!(
        std::fs::read_to_string(&inside).unwrap_or_default(),
        "aaa\n",
        "the read-only project bind keeps inside.txt unchanged: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}
