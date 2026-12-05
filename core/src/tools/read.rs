use std::path::PathBuf;

use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;

use super::{FolderAccess, check_sensitive_path, is_outside_workspace, str_field, truncate};
use crate::tool::{Tool, ToolError, ToolOutput, schema_for};

/// The most lines returned when no `limit` is given.
const DEFAULT_LIMIT: usize = 2000;
/// The most bytes returned in one call.
const MAX_BYTES: usize = 50_000;

/// Reads a text file.
#[derive(Debug, Clone)]
pub struct Read {
    workspace_root: Option<PathBuf>,
    access: FolderAccess,
}

impl Read {
    /// Reads within `access`. Without restrictions, reading outside the working directory
    /// asks for approval; with them, reading outside the allowed folders is refused.
    pub fn new(access: FolderAccess) -> Self {
        Read {
            workspace_root: std::env::current_dir().ok(),
            access,
        }
    }

    /// Uses the current working directory as the workspace boundary for approval checks.
    pub fn from_cwd() -> Self {
        Read::new(FolderAccess::unrestricted())
    }

    /// Uses an explicit directory as the workspace boundary.
    pub fn with_root(workspace_root: impl Into<PathBuf>) -> Self {
        Read {
            workspace_root: Some(workspace_root.into()),
            access: FolderAccess::unrestricted(),
        }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct ReadInput {
    /// Path of the file to read.
    path: String,
    /// Line to start at, counting from 1. Defaults to 1.
    offset: Option<usize>,
    /// Maximum number of lines to return. Defaults to 2000.
    limit: Option<usize>,
}

#[async_trait]
impl Tool for Read {
    fn name(&self) -> &str {
        "read"
    }

    fn description(&self) -> &str {
        "Read a text file. Returns up to 2000 lines by default; use offset and limit to read \
         other parts of long files."
    }

    fn input_schema(&self) -> Schema {
        schema_for::<ReadInput>()
    }

    fn needs_approval_for(&self, input: &Value) -> bool {
        let Some(path) = input.get("path").and_then(|v| v.as_str()) else {
            return false;
        };
        // Within an environment the allowed folders decide, and anything else is refused.
        if self.access.is_restricted() {
            return false;
        }
        match &self.workspace_root {
            Some(root) => is_outside_workspace(path, root),
            None => true,
        }
    }

    fn summarize(&self, input: &Value) -> String {
        format!("read {}", str_field(input, "path"))
    }

    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
        let input: ReadInput = serde_json::from_value(input)?;
        check_sensitive_path(&input.path, self.workspace_root.as_deref())?;
        self.access.check(&input.path)?;
        let text = tokio::fs::read_to_string(&input.path)
            .await
            .map_err(|err| ToolError::Failed(format!("cannot read {}: {err}", input.path)))?;

        let offset = input.offset.unwrap_or(1).max(1);
        let limit = input.limit.unwrap_or(DEFAULT_LIMIT);
        let total = text.lines().count();
        let selected: Vec<&str> = text.lines().skip(offset - 1).take(limit).collect();

        let mut output = selected.join("\n");
        let last = offset - 1 + selected.len();
        if last < total {
            output.push_str(&format!(
                "\n[lines {offset}-{last} of {total}; use offset={} to read more]",
                last + 1
            ));
        }
        Ok(truncate(&output, MAX_BYTES))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file_with(lines: usize) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        let text: Vec<String> = (1..=lines).map(|n| format!("line {n}")).collect();
        std::fs::write(file.path(), text.join("\n")).unwrap();
        file
    }

    #[tokio::test]
    async fn reads_a_whole_file() {
        let file = file_with(3);
        let output = Read::from_cwd()
            .run(json!({ "path": file.path() }))
            .await
            .unwrap();
        assert_eq!(output, "line 1\nline 2\nline 3");
    }

    #[tokio::test]
    async fn reads_a_range_and_says_there_is_more() {
        let file = file_with(10);
        let output = Read::from_cwd()
            .run(json!({ "path": file.path(), "offset": 3, "limit": 2 }))
            .await
            .unwrap();
        assert_eq!(
            output,
            "line 3\nline 4\n[lines 3-4 of 10; use offset=5 to read more]"
        );
    }

    #[tokio::test]
    async fn missing_file_is_an_error() {
        let err = Read::from_cwd()
            .run(json!({ "path": "/definitely/not/here" }))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Failed(_)));
    }

    #[test]
    fn outside_workspace_requires_approval() {
        let workspace = tempfile::tempdir().unwrap();
        let inside = workspace.path().join("src/main.rs");
        std::fs::create_dir_all(inside.parent().unwrap()).unwrap();
        std::fs::write(&inside, "fn main() {}").unwrap();

        let outside = tempfile::NamedTempFile::new().unwrap();
        let read = Read::with_root(workspace.path());

        assert!(!read.needs_approval_for(&json!({ "path": inside })));
        assert!(read.needs_approval_for(&json!({ "path": outside.path() })));
        assert!(read.needs_approval_for(&json!({ "path": "../escape.txt" })));
    }
}
