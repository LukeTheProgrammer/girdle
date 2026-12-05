//! Command-line arguments.

pub const USAGE: &str = "\
Usage: girdle [options]

Options:
  -c, --continue        Continue the latest session started in this directory
  -r, --resume <id>     Continue a saved session, by id or file path
      --sessions        List saved sessions and exit
      --no-save         Do not save this session
  -h, --help            Show this help

Environment (also read from a .env file in this directory or a parent):
  OPENROUTER_API_KEY    Use OpenRouter (the default when set)
  ANTHROPIC_API_KEY     Use the Anthropic API (when no OpenRouter key is set)
  GIRDLE_PROVIDER       openrouter, anthropic, openai or openai-compatible
  GIRDLE_BASE_URL       API base URL, e.g. http://localhost:11434/v1 for Ollama
  GIRDLE_API_KEY        API key, overriding the provider's own variable
  GIRDLE_MODEL          Model id (default: the provider's default)
  GIRDLE_MAX_TOKENS     Longest reply, in tokens
  GIRDLE_EFFORT         low, medium, high, xhigh or max (default high)
  GIRDLE_COMPACT_AT     Input tokens at which older context is summarized (default 150000)
  GIRDLE_HOME           Where sessions are saved (default ~/.local/share/girdle)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run { resume: Resume, save: bool },
    ListSessions,
    Help,
}

/// Which conversation to start with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resume {
    New,
    /// The latest session started in the current directory.
    Latest,
    /// A session id or file path.
    Session(String),
}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut resume = Resume::New;
    let mut save = true;
    let mut args = args.into_iter();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--sessions" => return Ok(Command::ListSessions),
            "-c" | "--continue" => resume = Resume::Latest,
            "-r" | "--resume" => {
                let id = args
                    .next()
                    .ok_or_else(|| format!("{arg} needs a session id"))?;
                resume = Resume::Session(id);
            }
            "--no-save" => save = false,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Command::Run { resume, save })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Command, String> {
        parse(args.iter().map(|arg| arg.to_string()))
    }

    #[test]
    fn defaults_to_a_new_saved_session() {
        assert_eq!(
            parse_args(&[]),
            Ok(Command::Run {
                resume: Resume::New,
                save: true
            })
        );
    }

    #[test]
    fn parses_resume_options() {
        assert_eq!(
            parse_args(&["-c", "--no-save"]),
            Ok(Command::Run {
                resume: Resume::Latest,
                save: false
            })
        );
        assert_eq!(
            parse_args(&["--resume", "20261205-054012"]),
            Ok(Command::Run {
                resume: Resume::Session("20261205-054012".into()),
                save: true
            })
        );
        assert_eq!(parse_args(&["--sessions"]), Ok(Command::ListSessions));
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse_args(&["--resume"]).is_err());
        assert!(parse_args(&["--bogus"]).is_err());
    }
}
