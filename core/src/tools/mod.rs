//! The built-in tools: read, write, edit and bash.
//!
//! Relative paths are resolved against the process's working directory.

mod bash;
mod edit;
mod read;
mod write;

pub use bash::{Bash, SCRUBBED_ENV_VARS};
pub use edit::Edit;
pub use read::Read;
pub use write::Write;

use std::path::{Component, Path, PathBuf};

use crate::tool::{Tool, ToolError};

/// The default tool set, with no folder restrictions.
pub fn default_tools() -> Vec<Box<dyn Tool>> {
    tools_for(FolderAccess::unrestricted(), Bash::new())
}

/// The tool set for an environment: file tools limited to `access`, and `bash`.
pub fn tools_for(access: FolderAccess, bash: Bash) -> Vec<Box<dyn Tool>> {
    vec![
        Box::new(Read::new(access.clone())),
        Box::new(Write::new(access.clone())),
        Box::new(Edit::new(access)),
        Box::new(bash),
    ]
}

/// The folders the file tools may use: every folder of the environment, subfolders
/// included. Unrestricted when Girdle runs without environments (tests, embedding).
#[derive(Debug, Clone, Default)]
pub struct FolderAccess {
    environment: String,
    /// `None` means anywhere.
    folders: Option<Vec<PathBuf>>,
}

impl FolderAccess {
    pub fn unrestricted() -> Self {
        FolderAccess::default()
    }

    /// Only `folders` (and what is inside them), for the environment `environment`.
    pub fn only(environment: impl Into<String>, folders: Vec<PathBuf>) -> Self {
        let folders = folders
            .into_iter()
            .map(|folder| canonicalize_best_effort(&folder).unwrap_or(folder))
            .collect();
        FolderAccess {
            environment: environment.into(),
            folders: Some(folders),
        }
    }

    pub fn is_restricted(&self) -> bool {
        self.folders.is_some()
    }

    /// The allowed folders, resolved. Empty when unrestricted.
    pub fn folders(&self) -> &[PathBuf] {
        self.folders.as_deref().unwrap_or(&[])
    }

    /// Whether `path` (absolute, resolved) is inside an allowed folder.
    pub fn allows(&self, path: &Path) -> bool {
        match &self.folders {
            None => true,
            Some(folders) => folders.iter().any(|folder| path.starts_with(folder)),
        }
    }

    /// Refuses `raw_path` (relative to the working directory) when it resolves outside the
    /// allowed folders, symlinks included.
    pub(crate) fn check(&self, raw_path: &str) -> Result<(), ToolError> {
        if self.folders.is_none() {
            return Ok(());
        }
        let cwd = std::env::current_dir().ok();
        let candidate = resolve_candidate(raw_path, cwd.as_deref());
        let resolved = canonicalize_best_effort(&candidate).unwrap_or(candidate);
        if self.allows(&resolved) || is_bash_log(&resolved) {
            Ok(())
        } else {
            Err(ToolError::Failed(format!(
                "refusing {raw_path}: it is outside the folders the {} environment may use. \
                 The user can allow a folder with `girdle env allow --env {} <dir>`.",
                self.environment, self.environment
            )))
        }
    }
}

/// Whether `path` is one of the files where the bash tool saves long output, which the
/// model is told to read.
fn is_bash_log(path: &Path) -> bool {
    let temp = std::env::temp_dir();
    let temp = canonicalize_best_effort(&temp).unwrap_or(temp);
    path.parent() == Some(temp.as_path())
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with("girdle-bash-") && name.ends_with(".log"))
}

/// Checks whether `raw_path` resolves outside `workspace_root`.
///
/// Missing paths or canonicalization failures are treated conservatively as outside the
/// workspace so the user is asked for approval.
pub(crate) fn is_outside_workspace(raw_path: &str, workspace_root: &Path) -> bool {
    let Ok(root) = std::fs::canonicalize(workspace_root) else {
        return true;
    };
    let candidate = resolve_candidate(raw_path, Some(&root));
    let Some(resolved) = canonicalize_best_effort(&candidate) else {
        return true;
    };
    !resolved.starts_with(&root)
}

/// Refuses access to well-known credential stores (OS key material, cloud credentials,
/// and Girdle's own credential/config files).
pub(crate) fn check_sensitive_path(
    raw_path: &str,
    workspace_root: Option<&Path>,
) -> Result<(), ToolError> {
    check_sensitive_path_with_env(raw_path, workspace_root, |name| std::env::var_os(name))
}

pub(crate) fn check_sensitive_path_with_env(
    raw_path: &str,
    workspace_root: Option<&Path>,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<(), ToolError> {
    let base = workspace_root
        .map(Path::to_path_buf)
        .or_else(|| std::env::current_dir().ok());
    let candidate = resolve_candidate(raw_path, base.as_deref());
    let resolved = canonicalize_best_effort(&candidate).unwrap_or(candidate);

    for blocked in sensitive_paths(&var) {
        let blocked_resolved = canonicalize_best_effort(&blocked).unwrap_or(blocked);
        if resolved == blocked_resolved || resolved.starts_with(&blocked_resolved) {
            return Err(ToolError::Failed(format!(
                "refusing to access sensitive credential path: {raw_path}"
            )));
        }
    }
    Ok(())
}

fn resolve_candidate(raw_path: &str, base: Option<&Path>) -> PathBuf {
    let path = Path::new(raw_path);
    let joined = if path.is_relative() {
        match base {
            Some(base) => base.join(path),
            None => path.to_path_buf(),
        }
    } else {
        path.to_path_buf()
    };
    normalize_lexical(&joined)
}

/// Canonicalizes `path`, or its deepest existing ancestor with remaining components
/// appended, so symlinks are resolved even for not-yet-created targets.
fn canonicalize_best_effort(path: &Path) -> Option<PathBuf> {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return Some(canonical);
    }
    let mut current = path.to_path_buf();
    let mut tail = Vec::new();
    while !current.exists() {
        let name = current.file_name()?.to_os_string();
        tail.push(name);
        if !current.pop() {
            return None;
        }
    }
    let mut canonical = std::fs::canonicalize(&current).ok()?;
    for part in tail.into_iter().rev() {
        canonical.push(part);
    }
    Some(canonical)
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component.as_os_str());
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn sensitive_paths(var: &dyn Fn(&str) -> Option<std::ffi::OsString>) -> Vec<PathBuf> {
    let env = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    let mut paths = Vec::new();

    if let Some(home) = env("HOME") {
        for rel in [
            ".ssh",
            ".aws",
            ".gnupg",
            ".kube",
            ".docker/config.json",
            ".netrc",
            ".git-credentials",
        ] {
            paths.push(home.join(rel));
        }
        // Settings choose where requests (and so the API key) are sent.
        paths.push(home.join(".girdle"));
        if env("XDG_CONFIG_HOME").is_none() {
            paths.push(home.join(".config/girdle"));
        }
        if env("XDG_DATA_HOME").is_none() {
            paths.push(home.join(".local/share/girdle/credentials.json"));
        }
    }
    if let Some(xdg_config) = env("XDG_CONFIG_HOME") {
        paths.push(xdg_config.join("girdle"));
    }
    if let Some(xdg_data) = env("XDG_DATA_HOME") {
        paths.push(xdg_data.join("girdle/credentials.json"));
    }
    if let Some(settings) = env("GIRDLE_SETTINGS") {
        paths.push(settings);
    }
    if let Some(girdle_home) = env("GIRDLE_HOME") {
        paths.push(girdle_home.join("credentials.json"));
    }
    paths
}

/// Cuts `text` to at most `max_bytes`, keeping whole characters, and says how much was cut.
fn truncate(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[output truncated: {} of {} bytes shown]",
        &text[..end],
        end,
        text.len()
    )
}

/// Cuts `text` to about `max_bytes` by dropping the middle, keeping the start and the end.
///
/// Command output usually has its most useful part (errors, test summaries) at the end, so
/// keeping only the start would lose it. `note` is added where the middle was cut.
fn truncate_middle(text: &str, max_bytes: usize, note: &str) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut head_end = max_bytes / 2;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - (max_bytes - head_end);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n[... {omitted} bytes omitted{note} ...]\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

/// Returns the value of a string field of a tool's input, for summaries.
fn str_field<'a>(input: &'a serde_json::Value, field: &str) -> &'a str {
    input.get(field).and_then(|v| v.as_str()).unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_keeps_short_text() {
        assert_eq!(truncate("abc", 10), "abc");
    }

    #[test]
    fn truncate_middle_keeps_head_and_tail() {
        let text = format!("{}{}{}", "a".repeat(10), "b".repeat(100), "c".repeat(10));
        let out = truncate_middle(&text, 20, "; see log");
        assert_eq!(
            out,
            format!(
                "{}\n[... 100 bytes omitted; see log ...]\n{}",
                "a".repeat(10),
                "c".repeat(10)
            )
        );
        assert_eq!(truncate_middle("short", 20, ""), "short");
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        let out = truncate("héllo", 2); // 'é' spans bytes 1..3
        assert!(out.starts_with("h\n[output truncated: 1 of 6 bytes"));
    }

    #[test]
    fn folder_access_allows_only_its_folders_and_follows_symlinks() {
        let allowed = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("secret.txt"), "x").unwrap();
        let access = FolderAccess::only("work", vec![allowed.path().to_owned()]);

        let inside = allowed.path().join("src/new.rs");
        assert!(access.check(inside.to_str().unwrap()).is_ok());
        let outside = other.path().join("secret.txt");
        let err = access
            .check(outside.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("work environment"), "{err}");
        assert!(
            access
                .check(&format!("{}/../x", allowed.path().display()))
                .is_err()
        );

        #[cfg(unix)]
        {
            let link = allowed.path().join("escape");
            std::os::unix::fs::symlink(other.path(), &link).unwrap();
            assert!(
                access
                    .check(link.join("secret.txt").to_str().unwrap())
                    .is_err()
            );
        }
        assert!(FolderAccess::unrestricted().check("/etc/hostname").is_ok());
    }

    #[test]
    fn blocks_sensitive_credential_paths_and_symlinks() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();

        let ssh_key = home.path().join(".ssh/id_ed25519");
        std::fs::create_dir_all(ssh_key.parent().unwrap()).unwrap();
        std::fs::write(&ssh_key, "private").unwrap();

        let girdle_env = home.path().join(".config/girdle/.env");
        std::fs::create_dir_all(girdle_env.parent().unwrap()).unwrap();
        std::fs::write(&girdle_env, "OPENROUTER_API_KEY=secret").unwrap();

        let creds = home.path().join(".local/share/girdle/credentials.json");
        std::fs::create_dir_all(creds.parent().unwrap()).unwrap();
        std::fs::write(&creds, "{}").unwrap();

        let settings = home.path().join(".girdle/settings.json");
        std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
        std::fs::write(&settings, "{}").unwrap();

        let normal = workspace.path().join("src/main.rs");
        std::fs::create_dir_all(normal.parent().unwrap()).unwrap();
        std::fs::write(&normal, "fn main() {}").unwrap();

        let var = |name: &str| (name == "HOME").then(|| home.path().as_os_str().to_os_string());

        assert!(
            check_sensitive_path_with_env(&ssh_key.to_string_lossy(), Some(workspace.path()), var)
                .is_err()
        );
        assert!(
            check_sensitive_path_with_env(
                &girdle_env.to_string_lossy(),
                Some(workspace.path()),
                var
            )
            .is_err()
        );
        assert!(
            check_sensitive_path_with_env(&creds.to_string_lossy(), Some(workspace.path()), var)
                .is_err()
        );
        assert!(check_sensitive_path_with_env("src/main.rs", Some(workspace.path()), var).is_ok());

        #[cfg(unix)]
        {
            let link = workspace.path().join("sneaky");
            std::os::unix::fs::symlink(&girdle_env, &link).unwrap();
            assert!(check_sensitive_path_with_env("sneaky", Some(workspace.path()), var).is_err());
        }
    }
}
