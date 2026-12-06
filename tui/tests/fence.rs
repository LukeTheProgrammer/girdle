//! Runs Girdle's binary as the bash fence and checks it really keeps commands inside the
//! allowed folders. Skipped where the system cannot fence commands.

use std::path::Path;
use std::process::Command;

fn fenced(allowed: &Path, script: &str) -> std::process::Output {
    let mut args = vec!["__sandbox".to_owned(), "--rw".to_owned()];
    args.push(allowed.display().to_string());
    for dir in girdle_core::sandbox::default_read_only(None) {
        args.push("--ro".to_owned());
        args.push(dir.display().to_string());
    }
    args.extend(["--rw", "/dev", "--", "bash", "-c", script].map(str::to_owned));
    Command::new(env!("CARGO_BIN_EXE_girdle"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn the_fence_blocks_files_outside_the_allowed_folder() {
    if !girdle_core::sandbox::is_supported() {
        eprintln!("skipped: this system cannot fence commands");
        return;
    }
    let allowed = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let secret = other.path().join("secret.txt");
    std::fs::write(&secret, "secret").unwrap();

    let inside = fenced(
        allowed.path(),
        &format!(
            "echo hi > {0}/a.txt && cat {0}/a.txt",
            allowed.path().display()
        ),
    );
    assert!(inside.status.success(), "{inside:?}");
    assert_eq!(String::from_utf8_lossy(&inside.stdout), "hi\n");

    let read = fenced(allowed.path(), &format!("cat {}", secret.display()));
    assert!(!read.status.success());
    // Linux says "Permission denied", macOS "Operation not permitted".
    let stderr = String::from_utf8_lossy(&read.stderr);
    assert!(
        stderr.contains("Permission denied") || stderr.contains("Operation not permitted"),
        "{stderr}"
    );

    let write = fenced(
        allowed.path(),
        &format!("echo x > {}/new.txt", other.path().display()),
    );
    assert!(!write.status.success());
    assert!(!other.path().join("new.txt").exists());
}
