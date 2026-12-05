//! Command-line arguments.

pub const USAGE: &str = "\
Usage: girdle [options]
       girdle auth <login | set [<provider>] [--stdin] | status | delete [<provider>]>

Options:
  -c, --continue        Continue the latest session started in this directory
  -r, --resume <id>     Continue a saved session, by id or file path
      --sessions        List saved sessions and exit
      --no-save         Do not save this session
      --inline          Use the bottom of the terminal instead of the full screen, and
                        print finished messages into the normal scrollback
  -h, --help            Show this help

Auth subcommands:
  auth login            Log in to OpenRouter in your browser (OAuth PKCE)
  auth set [provider]   Prompt (masked) for an API key and store it securely
  auth status           Show configured providers and where keys are stored
  auth delete [prov]    Delete stored credentials (for one provider, or all)

Environment (overrides stored credentials):
  OPENROUTER_API_KEY    Use OpenRouter (the default when set)
  ANTHROPIC_API_KEY     Use the Anthropic API (when no OpenRouter key is set)
  OPENAI_API_KEY        Use OpenAI (when GIRDLE_PROVIDER=openai)
  GIRDLE_PROVIDER       openrouter, anthropic, openai or openai-compatible
  GIRDLE_BASE_URL       API base URL, e.g. http://localhost:11434/v1 for Ollama
  GIRDLE_API_KEY        API key, overriding the provider's own variable
  GIRDLE_MODEL          Model id (default: the provider's default)
  GIRDLE_MAX_TOKENS     Longest reply, in tokens
  GIRDLE_EFFORT         low, medium, high, xhigh or max (default high)
  GIRDLE_COMPACT_AT     Input tokens at which older context is summarized (default 150000)
  GIRDLE_HOME           Where sessions and fallback credentials live (default ~/.local/share/girdle)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run {
        resume: Resume,
        save: bool,
        inline: bool,
    },
    Auth(AuthCommand),
    ListSessions,
    Help,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthCommand {
    Login,
    Set {
        provider: Option<String>,
        stdin: bool,
    },
    Status,
    Delete {
        provider: Option<String>,
    },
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
    let mut args = args.into_iter().peekable();
    if args.peek().is_some_and(|arg| arg == "auth") {
        let _ = args.next();
        return parse_auth(args);
    }

    let mut resume = Resume::New;
    let mut save = true;
    let mut inline = false;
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
            "--inline" => inline = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Command::Run {
        resume,
        save,
        inline,
    })
}

fn parse_auth(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let Some(sub) = args.next() else {
        return Ok(Command::Auth(AuthCommand::Status));
    };
    match sub.as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "login" => {
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument for `auth login`: {extra}"));
            }
            Ok(Command::Auth(AuthCommand::Login))
        }
        "status" => {
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument for `auth status`: {extra}"));
            }
            Ok(Command::Auth(AuthCommand::Status))
        }
        "set" => {
            let mut provider = None;
            let mut stdin = false;
            for arg in args {
                match arg.as_str() {
                    "--stdin" => stdin = true,
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option for `auth set`: {other}"));
                    }
                    other if provider.is_none() => provider = Some(other.to_owned()),
                    other => return Err(format!("unexpected argument for `auth set`: {other}")),
                }
            }
            Ok(Command::Auth(AuthCommand::Set { provider, stdin }))
        }
        "delete" | "logout" => {
            let provider = args.next();
            if let Some(extra) = args.next() {
                return Err(format!("unexpected argument for `auth delete`: {extra}"));
            }
            Ok(Command::Auth(AuthCommand::Delete { provider }))
        }
        other => Err(format!(
            "unknown auth subcommand `{other}`: use login, set, status or delete"
        )),
    }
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
                save: true,
                inline: false,
            })
        );
    }

    #[test]
    fn parses_resume_options() {
        assert_eq!(
            parse_args(&["-c", "--no-save"]),
            Ok(Command::Run {
                resume: Resume::Latest,
                save: false,
                inline: false,
            })
        );
        assert_eq!(
            parse_args(&["--resume", "20261205-054012"]),
            Ok(Command::Run {
                resume: Resume::Session("20261205-054012".into()),
                save: true,
                inline: false,
            })
        );
        assert_eq!(parse_args(&["--sessions"]), Ok(Command::ListSessions));
        assert_eq!(
            parse_args(&["--inline"]),
            Ok(Command::Run {
                resume: Resume::New,
                save: true,
                inline: true,
            })
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse_args(&["--resume"]).is_err());
        assert!(parse_args(&["--bogus"]).is_err());
        assert!(parse_args(&["auth", "bogus"]).is_err());
    }

    #[test]
    fn parses_auth_subcommands() {
        assert_eq!(
            parse_args(&["auth"]),
            Ok(Command::Auth(AuthCommand::Status))
        );
        assert_eq!(
            parse_args(&["auth", "login"]),
            Ok(Command::Auth(AuthCommand::Login))
        );
        assert_eq!(
            parse_args(&["auth", "set", "openrouter", "--stdin"]),
            Ok(Command::Auth(AuthCommand::Set {
                provider: Some("openrouter".into()),
                stdin: true,
            }))
        );
        assert_eq!(
            parse_args(&["auth", "delete", "anthropic"]),
            Ok(Command::Auth(AuthCommand::Delete {
                provider: Some("anthropic".into()),
            }))
        );
    }
}
