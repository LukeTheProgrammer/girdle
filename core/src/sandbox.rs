//! The fence around bash commands: it limits a command, and everything it starts, to the
//! folders its environment may use. On Linux it uses Landlock; on macOS, the Seatbelt
//! sandbox that `sandbox-exec` also uses.
//!
//! Landlock can only be turned on from inside the process to be fenced, so the bash tool
//! does not run
//! `bash` directly: it runs Girdle's own binary as `girdle __sandbox --rw <dir>… --ro
//! <dir>… -- bash -c <command>`, which fences itself with [`exec_fenced`] and then becomes
//! bash. On macOS the same launcher becomes `sandbox-exec -p <profile> -- bash -c …`
//! instead, with a profile built from the same folder lists. Girdle itself, and every other program, are unaffected, and a fenced process cannot
//! lift its fence.
//!
//! Where neither is available (other systems, old or configured-off Linux kernels),
//! [`is_supported`] says so and commands run unfenced.

use std::path::{Path, PathBuf};

/// The argument that makes Girdle's binary act as the fence.
pub const SANDBOX_ARG: &str = "__sandbox";

/// Folders every fenced command may read (and run programs from), when they exist: the
/// system, plus a few per-user tool locations.
pub fn default_read_only(home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = [
        "/usr", "/bin", "/sbin", "/lib", "/lib64", "/lib32", "/etc", "/opt", "/proc", "/sys",
        "/run", "/nix", "/snap", "/var/lib", "/srv",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if cfg!(target_os = "macos") {
        paths.extend(
            [
                "/System",
                "/Library",
                "/Applications/Xcode.app",
                "/private/etc",
                "/private/var/db/timezone",
                "/private/var/select",
                "/opt/homebrew",
                "/usr/local",
            ]
            .iter()
            .map(PathBuf::from),
        );
    }
    if let Some(home) = home {
        for rel in [
            ".gitconfig",
            ".config/git",
            ".local/bin",
            ".nvm",
            ".bun",
            ".deno",
        ] {
            paths.push(home.join(rel));
        }
    }
    paths
}

/// Folders every fenced command may read and write, when they exist: temporary files,
/// devices such as `/dev/null`, and common build-tool caches.
pub fn default_read_write(home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = ["/tmp", "/var/tmp", "/dev"]
        .iter()
        .map(PathBuf::from)
        .collect();
    if cfg!(target_os = "macos") {
        // The per-user temporary folder ($TMPDIR, under /var/folders), which most tools
        // use there instead of /tmp.
        paths.push(std::env::temp_dir());
    }
    if let Some(home) = home {
        for rel in [
            ".cargo",
            ".rustup",
            ".npm",
            ".cache",
            ".pnpm-store",
            ".yarn",
        ] {
            paths.push(home.join(rel));
        }
    }
    paths
}

/// What a fenced command may use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fence {
    /// Girdle's binary, which applies the fence and then runs the command.
    pub launcher: PathBuf,
    pub read_write: Vec<PathBuf>,
    pub read_only: Vec<PathBuf>,
}

impl Fence {
    /// The arguments for the launcher to run `program` with `args` inside the fence.
    pub fn args(&self, program: &str, args: &[&str]) -> Vec<String> {
        let mut out = vec![SANDBOX_ARG.to_owned()];
        for path in &self.read_write {
            out.push("--rw".to_owned());
            out.push(path.display().to_string());
        }
        for path in &self.read_only {
            out.push("--ro".to_owned());
            out.push(path.display().to_string());
        }
        out.push("--".to_owned());
        out.push(program.to_owned());
        out.extend(args.iter().map(|a| (*a).to_owned()));
        out
    }
}

/// Whether this system can fence commands.
pub fn is_supported() -> bool {
    imp::is_supported()
}

/// Runs as `girdle __sandbox --rw <dir>… --ro <dir>… -- <program> <args>…`: fences this
/// process, then replaces it with the program. Only returns on failure, with a message.
pub fn exec_fenced(args: &[String]) -> String {
    let Some(split) = args.iter().position(|a| a == "--") else {
        return "usage: girdle __sandbox [--rw <dir>]… [--ro <dir>]… -- <program> [args]…"
            .to_owned();
    };
    let (options, command) = (&args[..split], &args[split + 1..]);
    let Some((program, program_args)) = command.split_first() else {
        return "no program to run".to_owned();
    };
    let mut read_write = Vec::new();
    let mut read_only = Vec::new();
    let mut options = options.iter();
    while let Some(option) = options.next() {
        let Some(path) = options.next() else {
            return format!("{option} needs a folder");
        };
        match option.as_str() {
            "--rw" => read_write.push(PathBuf::from(path)),
            "--ro" => read_only.push(PathBuf::from(path)),
            other => return format!("unknown option {other}"),
        }
    }
    let mut command = match imp::command(&read_write, &read_only, program) {
        Ok(command) => command,
        Err(err) => return format!("cannot fence the command: {err}"),
    };
    command.args(program_args);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = command.exec();
        format!("cannot run {program}: {err}")
    }
    #[cfg(not(unix))]
    {
        let _ = command;
        format!("cannot run {program} in a fence on this system")
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    use landlock::{
        ABI, Access, AccessFs, CompatLevel, Compatible, Ruleset, RulesetAttr, RulesetCreatedAttr,
        RulesetStatus, path_beneath_rules,
    };

    /// The newest Landlock ABI whose file-system rights the fence uses. Older kernels get
    /// what they support.
    const ABI_USED: ABI = ABI::V5;

    pub fn is_supported() -> bool {
        Ruleset::default()
            .set_compatibility(CompatLevel::HardRequirement)
            .handle_access(AccessFs::from_all(ABI::V1))
            .and_then(|ruleset| ruleset.create())
            .is_ok()
    }

    pub fn restrict(read_write: &[PathBuf], read_only: &[PathBuf]) -> Result<(), String> {
        let status = Ruleset::default()
            .handle_access(AccessFs::from_all(ABI_USED))
            .and_then(|ruleset| ruleset.create())
            .and_then(|ruleset| {
                ruleset.add_rules(path_beneath_rules(read_write, AccessFs::from_all(ABI_USED)))
            })
            .and_then(|ruleset| {
                ruleset.add_rules(path_beneath_rules(read_only, AccessFs::from_read(ABI_USED)))
            })
            .and_then(|ruleset| ruleset.restrict_self())
            .map_err(|err| err.to_string())?;
        if status.ruleset == RulesetStatus::NotEnforced {
            return Err("Landlock is not available on this system".to_owned());
        }
        Ok(())
    }

    /// Fences this process, then returns the command to replace it with.
    pub fn command(
        read_write: &[PathBuf],
        read_only: &[PathBuf],
        program: &str,
    ) -> Result<std::process::Command, String> {
        restrict(read_write, read_only)?;
        Ok(std::process::Command::new(program))
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Applies a Seatbelt profile to the program it runs. Deprecated by Apple but still
    /// shipped and supported; Girdle's workspace forbids `unsafe`, so the fence runs it
    /// rather than calling `sandbox_init` itself.
    const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

    pub fn is_supported() -> bool {
        Path::new(SANDBOX_EXEC).is_file()
    }

    /// A Seatbelt profile that, like the Landlock fence, only limits files: everything
    /// else (processes, network, Mach services) stays allowed. Reading file metadata stays
    /// allowed too, as Landlock does not limit it either and many tools stat parent folders.
    pub fn profile(read_write: &[PathBuf], read_only: &[PathBuf]) -> String {
        let mut out = String::from(
            "(version 1)\n(allow default)\n(deny file-read* file-write*)\n\
             (allow file-read-metadata)\n(allow file-read-data (literal \"/\"))\n",
        );
        for path in read_only.iter().chain(read_write) {
            if let Some(path) = resolve(path) {
                out.push_str(&format!("(allow file-read* (subpath {}))\n", quote(&path)));
            }
        }
        for path in read_write {
            if let Some(path) = resolve(path) {
                out.push_str(&format!(
                    "(allow file-write* file-ioctl (subpath {}))\n",
                    quote(&path)
                ));
            }
        }
        out
    }

    /// Seatbelt matches real paths (`/tmp` is `/private/tmp`), so symlinks are resolved;
    /// folders that do not exist are left out.
    fn resolve(path: &Path) -> Option<String> {
        std::fs::canonicalize(path)
            .ok()
            .map(|path| path.display().to_string())
    }

    fn quote(path: &str) -> String {
        format!("\"{}\"", path.replace('\\', "\\\\").replace('"', "\\\""))
    }

    pub fn command(
        read_write: &[PathBuf],
        read_only: &[PathBuf],
        program: &str,
    ) -> Result<Command, String> {
        let mut command = Command::new(SANDBOX_EXEC);
        command
            .arg("-p")
            .arg(profile(read_write, read_only))
            .arg("--")
            .arg(program);
        Ok(command)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn profile_resolves_symlinks_and_skips_missing_folders() {
            let profile = profile(&["/tmp".into()], &["/no/such/folder".into()]);
            assert!(profile.contains("(allow file-write* file-ioctl (subpath \"/private/tmp\"))"));
            assert!(!profile.contains("/no/such/folder"));
        }

        #[test]
        fn quotes_are_escaped() {
            assert_eq!(quote(r#"/a "b"\c"#), r#""/a \"b\"\\c""#);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod imp {
    use std::path::PathBuf;

    pub fn is_supported() -> bool {
        false
    }

    pub fn command(
        _read_write: &[PathBuf],
        _read_only: &[PathBuf],
        _program: &str,
    ) -> Result<std::process::Command, String> {
        Err("fencing commands needs Linux or macOS".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_arguments_round_trip_through_the_launcher_syntax() {
        let fence = Fence {
            launcher: "/bin/girdle".into(),
            read_write: vec!["/work".into()],
            read_only: vec!["/usr".into()],
        };
        assert_eq!(
            fence.args("bash", &["-c", "ls"]),
            vec![
                "__sandbox",
                "--rw",
                "/work",
                "--ro",
                "/usr",
                "--",
                "bash",
                "-c",
                "ls"
            ]
        );
    }

    #[test]
    fn bad_launcher_arguments_are_reported() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert!(exec_fenced(&args(&["--rw", "/x"])).contains("usage"));
        assert!(exec_fenced(&args(&["--rw", "/x", "--"])).contains("no program"));
        assert!(exec_fenced(&args(&["--bogus", "/x", "--", "true"])).contains("unknown option"));
    }
}
