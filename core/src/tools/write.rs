use std::path::Path;

use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;

use super::{FolderAccess, check_sensitive_path, str_field};
use crate::tool::{Tool, ToolError, ToolOutput, schema_for};

/// Creates or overwrites a file.
#[derive(Debug, Clone, Default)]
pub struct Write {
    access: FolderAccess,
}

impl Write {
    /// Writes only within `access`.
    pub fn new(access: FolderAccess) -> Self {
        Write { access }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct WriteInput {
    /// Path of the file to write. Missing parent directories are created.
    path: String,
    /// The full new contents of the file.
    content: String,
}

#[async_trait]
impl Tool for Write {
    fn name(&self) -> &str {
        "write"
    }

    fn description(&self) -> &str {
        "Create a file, or replace an existing file's contents entirely. Prefer edit for \
         changing part of an existing file."
    }

    fn input_schema(&self) -> Schema {
        schema_for::<WriteInput>()
    }

    fn needs_approval(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        let bytes = input
            .get("content")
            .and_then(|v| v.as_str())
            .map_or(0, str::len);
        format!("write {} ({bytes} bytes)", str_field(input, "path"))
    }

    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
        let input: WriteInput = serde_json::from_value(input)?;
        check_sensitive_path(&input.path, None)?;
        self.access.check(&input.path)?;
        let path = Path::new(&input.path);
        let fail =
            |err: std::io::Error| ToolError::Failed(format!("cannot write {}: {err}", input.path));

        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent).await.map_err(fail)?;
        }
        tokio::fs::write(path, &input.content).await.map_err(fail)?;
        Ok(format!(
            "Wrote {} bytes to {}",
            input.content.len(),
            input.path
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn writes_and_creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/c.txt");
        let output = Write::default()
            .run(json!({ "path": path, "content": "hello" }))
            .await
            .unwrap();
        assert!(output.starts_with("Wrote 5 bytes"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello");
    }

    #[test]
    fn needs_approval() {
        assert!(Write::default().needs_approval());
    }
}
