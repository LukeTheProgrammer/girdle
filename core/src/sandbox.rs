//! The fence around bash commands: on Linux, Landlock limits a command, and everything it
//! starts, to the folders its environment may use.
//!
//! Landlock is a kernel feature any process can use on itself without privileges. It can
//! only be turned on from inside the process to be fenced, so the bash tool does not run
//! `bash` directly: it runs Girdle's own binary as `girdle __sandbox --rw <dir>… --ro
//! <dir>… -- bash -c <command>`, which fences itself with [`exec_fenced`] and then becomes
//! bash. Girdle itself, and every other program, are unaffected, and a fenced process cannot
//! lift its fence.
//!
//! Where Landlock is missing (other systems, old or configured-off kernels),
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
    if let Err(err) = imp::restrict(&read_write, &read_only) {
        return format!("cannot fence the command: {err}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = std::process::Command::new(program)
            .args(program_args)
            .exec();
        format!("cannot run {program}: {err}")
    }
    #[cfg(not(unix))]
    {
        let _ = program_args;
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
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::path::PathBuf;

    pub fn is_supported() -> bool {
        false
    }

    pub fn restrict(_read_write: &[PathBuf], _read_only: &[PathBuf]) -> Result<(), String> {
        Err("fencing commands needs Linux".to_owned())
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
