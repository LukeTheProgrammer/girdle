//! In-memory secret wrapper and output redaction.

use std::fmt;

use zeroize::Zeroize;

/// A secret string whose contents are wiped on drop and hidden from formatting.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Self {
        SecretString(value.into())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl From<String> for SecretString {
    fn from(value: String) -> Self {
        SecretString::new(value)
    }
}

impl From<&str> for SecretString {
    fn from(value: &str) -> Self {
        SecretString::new(value)
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

impl Drop for SecretString {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

/// Replaces every non-empty secret in `secrets` inside `text` with `[REDACTED]`.
pub fn redact_secrets<'a>(
    text: &str,
    secrets: impl IntoIterator<Item = &'a SecretString>,
) -> String {
    let mut out = text.to_owned();
    for secret in secrets {
        let needle = secret.expose();
        if !needle.is_empty() && out.contains(needle) {
            out = out.replace(needle, "[REDACTED]");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_display_never_reveal_the_secret() {
        let secret = SecretString::new("sk-or-v1-super-secret");
        assert_eq!(format!("{secret:?}"), "[REDACTED]");
        assert_eq!(format!("{secret}"), "[REDACTED]");
        assert_eq!(secret.expose(), "sk-or-v1-super-secret");
    }

    #[test]
    fn redact_replaces_every_active_secret_and_ignores_empty() {
        let secrets = [
            SecretString::new(""),
            SecretString::new("sk-secret-1"),
            SecretString::new("sk-secret-2"),
        ];
        let text = "found sk-secret-1 and sk-secret-2 and sk-secret-1";
        assert_eq!(
            redact_secrets(text, &secrets),
            "found [REDACTED] and [REDACTED] and [REDACTED]"
        );
    }
}
