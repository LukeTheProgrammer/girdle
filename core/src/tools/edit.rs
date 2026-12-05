use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;

use super::{FolderAccess, check_sensitive_path, str_field};
use crate::tool::{Tool, ToolError, ToolOutput, schema_for};

/// Replaces one exact piece of text in a file.
#[derive(Debug, Clone, Default)]
pub struct Edit {
    access: FolderAccess,
}

impl Edit {
    /// Edits only within `access`.
    pub fn new(access: FolderAccess) -> Self {
        Edit { access }
    }
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct EditInput {
    /// Path of the file to edit.
    path: String,
    /// The exact text to replace. It must appear exactly once in the file.
    old_text: String,
    /// The text to put in its place.
    new_text: String,
}

#[async_trait]
impl Tool for Edit {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Replace one exact piece of text in a file. old_text must match the file exactly, \
         including whitespace, and appear exactly once; include surrounding lines to make it \
         unique."
    }

    fn input_schema(&self) -> Schema {
        schema_for::<EditInput>()
    }

    fn needs_approval(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        format!("edit {}", str_field(input, "path"))
    }

    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
        let input: EditInput = serde_json::from_value(input)?;
        if input.old_text.is_empty() {
            return Err(ToolError::InvalidInput("old_text must not be empty".into()));
        }
        check_sensitive_path(&input.path, None)?;
        self.access.check(&input.path)?;

        let text = tokio::fs::read_to_string(&input.path)
            .await
            .map_err(|err| ToolError::Failed(format!("cannot read {}: {err}", input.path)))?;

        match text.matches(&input.old_text).count() {
            0 => Err(ToolError::Failed(format!(
                "old_text was not found in {}",
                input.path
            ))),
            1 => {
                let updated = text.replacen(&input.old_text, &input.new_text, 1);
                tokio::fs::write(&input.path, updated)
                    .await
                    .map_err(|err| {
                        ToolError::Failed(format!("cannot write {}: {err}", input.path))
                    })?;
                Ok(format!("Edited {}", input.path))
            }
            n => Err(ToolError::Failed(format!(
                "old_text appears {n} times in {}; include more context so it matches once",
                input.path
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file_with(text: &str) -> tempfile::NamedTempFile {
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), text).unwrap();
        file
    }

    #[tokio::test]
    async fn replaces_a_unique_match() {
        let file = file_with("fn main() {\n    old();\n}\n");
        Edit::default()
            .run(json!({ "path": file.path(), "old_text": "old()", "new_text": "new()" }))
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(file.path()).unwrap(),
            "fn main() {\n    new();\n}\n"
        );
    }

    #[tokio::test]
    async fn refuses_a_missing_or_repeated_match() {
        let file = file_with("a a");
        for old_text in ["a", "b"] {
            let err = Edit::default()
                .run(json!({ "path": file.path(), "old_text": old_text, "new_text": "c" }))
                .await
                .unwrap_err();
            assert!(matches!(err, ToolError::Failed(_)));
        }
        assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "a a");
    }
}
