//! Command-line arguments.

pub const USAGE: &str = "\
Usage: girdle [options]
       girdle auth <login | set [<provider>] [--stdin] | status | delete [<provider>]>
       girdle model [show | set <model> [--provider <name>] | unset | list [--all]]
       girdle env <list | show | create | delete | rename | default | allow | disallow | var | secret>

Options:
  -c, --continue        Continue the latest session started in this directory
  -r, --resume <id>     Continue a saved session, by id or file path
      --sessions        List saved sessions and exit
      --no-save         Do not save this session
  -e, --env <name>      Use this environment (any command; default: default_environment)
  -m, --model <id>      Use this model for this run
  -p, --provider <name> Use this provider for this run: openrouter, groq, gemini,
                        cerebras, ollama, anthropic, openai or openai-compatible
      --inline          Use the bottom of the terminal instead of the full screen, and
                        print finished messages into the normal scrollback
  -h, --help            Show this help

Auth subcommands:
  auth login            Log in to OpenRouter in your browser (OAuth PKCE)
  auth set [provider]   Prompt (masked) for an API key and store it securely
  auth status           Show configured providers and where keys are stored
  auth delete [prov]    Delete stored credentials (for one provider, or all)

Model subcommands:
  model                 Choose a model from every provider with the arrow keys, and save
                        it as the default
  model show            Show the model and provider Girdle will use, and why
  model set <model>     Save the default model in ~/.girdle/settings.json
    [--provider <name>] ...and the default provider
  model unset           Remove the saved default model and provider
  model list [--all]    List OpenRouter models that support tools (free ones only,
                        unless --all)

Environment subcommands (allow, disallow, show, var and secret act on the environment
in use: the default one, or the one --env names):
  env list              List environments; * marks the default
  env show              Show the environment in use: folders, variables, secrets, settings
  env create <name>     Add an environment
  env delete <name>     Delete an environment, with its keys, secrets, sessions and usage
  env rename <old> <new>
  env default <name>    Make <name> the default environment
  env allow [dir]       Let the environment use a folder (default: this one)
  env disallow <dir>    Take a folder away
  env var set <NAME> <value> | env var unset <NAME>
                        Variables for the bash tool
  env secret set <NAME> [--stdin] | env secret delete <NAME> | env secret list
                        Secret variables for the bash tool, kept in the keyring

Settings are read from ~/.girdle/settings.json (or $GIRDLE_SETTINGS). Command-line
options win over environment variables, which win over the settings file.

Environment (overrides stored credentials and the settings file):
  OPENROUTER_API_KEY    Use OpenRouter (the default when set)
  ANTHROPIC_API_KEY     Use the Anthropic API (when no OpenRouter key is set)
  OPENAI_API_KEY        Use OpenAI (when GIRDLE_PROVIDER=openai)
  GROQ_API_KEY, GEMINI_API_KEY, CEREBRAS_API_KEY
                        Keys for those providers
  GIRDLE_PROVIDER       openrouter, groq, gemini, cerebras, ollama, anthropic, openai or
                        openai-compatible
  GIRDLE_BASE_URL       API base URL, e.g. http://localhost:11434/v1 for Ollama
  GIRDLE_API_KEY        API key, overriding the provider's own variable
  GIRDLE_MODEL          Model id (default: the provider's default)
  GIRDLE_MAX_TOKENS     Longest reply, in tokens
  GIRDLE_EFFORT         low, medium, high, xhigh or max (default high)
  GIRDLE_COMPACT_AT     Input tokens at which older context is summarized (default 150000)
  GIRDLE_HOME           Where sessions and fallback credentials live (default ~/.local/share/girdle)
  GIRDLE_SETTINGS       Settings file (default ~/.girdle/settings.json)";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Run(RunOptions),
    Auth(AuthCommand),
    Model(ModelCommand),
    Env(EnvCommand),
    ListSessions,
    Help,
}

/// Options for running the TUI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    pub resume: Resume,
    pub save: bool,
    pub inline: bool,
    /// `--model`, for this run only.
    pub model: Option<String>,
    /// `--provider`, for this run only.
    pub provider: Option<String>,
}

impl Default for RunOptions {
    fn default() -> Self {
        RunOptions {
            resume: Resume::New,
            save: true,
            inline: false,
            model: None,
            provider: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvCommand {
    List,
    Show,
    Create { name: String },
    Delete { name: String, yes: bool },
    Rename { from: String, to: String },
    Default { name: String },
    Allow { dir: Option<String> },
    Disallow { dir: String },
    SetVar { name: String, value: String },
    UnsetVar { name: String },
    SetSecret { name: String, stdin: bool },
    DeleteSecret { name: String },
    ListSecrets,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelCommand {
    /// Choose interactively.
    Pick,
    Show,
    Set {
        model: String,
        provider: Option<String>,
    },
    Unset,
    List {
        all: bool,
    },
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

/// Takes `--env <name>` (or `-e <name>`, `--env=<name>`) out of the arguments, wherever it
/// is, so every command accepts it.
pub fn split_env(args: Vec<String>) -> Result<(Option<String>, Vec<String>), String> {
    let mut env = None;
    let mut rest = Vec::with_capacity(args.len());
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--env" || arg == "-e" {
            let name = args
                .next()
                .filter(|name| !name.trim().is_empty())
                .ok_or_else(|| format!("{arg} needs an environment name"))?;
            env = Some(name);
        } else if let Some(name) = arg.strip_prefix("--env=") {
            env = Some(name.to_owned());
        } else {
            rest.push(arg);
        }
    }
    Ok((env, rest))
}

/// Parses the arguments after the program name.
pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, String> {
    let mut args = args.into_iter().peekable();
    match args.peek().map(String::as_str) {
        Some("auth") => {
            let _ = args.next();
            return parse_auth(args);
        }
        Some("env") => {
            let _ = args.next();
            return parse_env(args.collect());
        }
        Some("model") => {
            let _ = args.next();
            return parse_model(args);
        }
        _ => {}
    }

    let mut options = RunOptions::default();
    while let Some(arg) = args.next() {
        let mut value = |what: &str| {
            args.next()
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| format!("{arg} needs {what}"))
        };
        match arg.as_str() {
            "-h" | "--help" => return Ok(Command::Help),
            "--sessions" => return Ok(Command::ListSessions),
            "-c" | "--continue" => options.resume = Resume::Latest,
            "-r" | "--resume" => options.resume = Resume::Session(value("a session id")?),
            "-m" | "--model" => options.model = Some(value("a model id")?),
            "-p" | "--provider" => options.provider = Some(value("a provider name")?),
            "--no-save" => options.save = false,
            "--inline" => options.inline = true,
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(Command::Run(options))
}

fn parse_env(args: Vec<String>) -> Result<Command, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let yes = words.iter().any(|w| *w == "--yes" || *w == "-y");
    let stdin = words.contains(&"--stdin");
    let words: Vec<&str> = words
        .into_iter()
        .filter(|w| !matches!(*w, "--yes" | "-y" | "--stdin"))
        .collect();
    let one = |name: &str| name.to_owned();
    let command = match words.as_slice() {
        [] | ["show"] => EnvCommand::Show,
        ["-h" | "--help"] => return Ok(Command::Help),
        ["list"] => EnvCommand::List,
        ["create", name] => EnvCommand::Create { name: one(name) },
        ["delete", name] => EnvCommand::Delete {
            name: one(name),
            yes,
        },
        ["rename", from, to] => EnvCommand::Rename {
            from: one(from),
            to: one(to),
        },
        ["default", name] => EnvCommand::Default { name: one(name) },
        ["allow"] => EnvCommand::Allow { dir: None },
        ["allow", dir] => EnvCommand::Allow {
            dir: Some(one(dir)),
        },
        ["disallow", dir] => EnvCommand::Disallow { dir: one(dir) },
        ["var", "set", name, value] => EnvCommand::SetVar {
            name: one(name),
            value: one(value),
        },
        ["var", "unset", name] => EnvCommand::UnsetVar { name: one(name) },
        ["secret", "set", name] => EnvCommand::SetSecret {
            name: one(name),
            stdin,
        },
        ["secret", "delete", name] => EnvCommand::DeleteSecret { name: one(name) },
        ["secret", "list"] => EnvCommand::ListSecrets,
        _ => {
            return Err(format!(
                "cannot understand `girdle env {}`; see girdle --help",
                args.join(" ")
            ));
        }
    };
    Ok(Command::Env(command))
}

/// Fails if any arguments are left.
fn expect_end(mut args: impl Iterator<Item = String>, command: &str) -> Result<(), String> {
    match args.next() {
        Some(extra) => Err(format!("unexpected argument for `{command}`: {extra}")),
        None => Ok(()),
    }
}

fn parse_model(mut args: impl Iterator<Item = String>) -> Result<Command, String> {
    let Some(sub) = args.next() else {
        return Ok(Command::Model(ModelCommand::Pick));
    };
    match sub.as_str() {
        "-h" | "--help" => Ok(Command::Help),
        "show" => {
            expect_end(args, "model show")?;
            Ok(Command::Model(ModelCommand::Show))
        }
        "unset" => {
            expect_end(args, "model unset")?;
            Ok(Command::Model(ModelCommand::Unset))
        }
        "list" => {
            let mut all = false;
            for arg in args {
                match arg.as_str() {
                    "--all" => all = true,
                    other => return Err(format!("unexpected argument for `model list`: {other}")),
                }
            }
            Ok(Command::Model(ModelCommand::List { all }))
        }
        "set" => {
            let mut model = None;
            let mut provider = None;
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "-p" | "--provider" => {
                        provider = Some(
                            args.next()
                                .ok_or_else(|| format!("{arg} needs a provider name"))?,
                        );
                    }
                    other if other.starts_with('-') => {
                        return Err(format!("unknown option for `model set`: {other}"));
                    }
                    other if model.is_none() => model = Some(other.to_owned()),
                    other => return Err(format!("unexpected argument for `model set`: {other}")),
                }
            }
            let model = model.ok_or("`model set` needs a model id")?;
            Ok(Command::Model(ModelCommand::Set { model, provider }))
        }
        other => Err(format!(
            "unknown model subcommand `{other}`: use show, set, unset or list"
        )),
    }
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
        assert_eq!(parse_args(&[]), Ok(Command::Run(RunOptions::default())));
    }

    #[test]
    fn parses_resume_options() {
        assert_eq!(
            parse_args(&["-c", "--no-save"]),
            Ok(Command::Run(RunOptions {
                resume: Resume::Latest,
                save: false,
                ..RunOptions::default()
            }))
        );
        assert_eq!(
            parse_args(&["--resume", "20261205-054012"]),
            Ok(Command::Run(RunOptions {
                resume: Resume::Session("20261205-054012".into()),
                ..RunOptions::default()
            }))
        );
        assert_eq!(parse_args(&["--sessions"]), Ok(Command::ListSessions));
        assert_eq!(
            parse_args(&["--inline"]),
            Ok(Command::Run(RunOptions {
                inline: true,
                ..RunOptions::default()
            }))
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        assert!(parse_args(&["--resume"]).is_err());
        assert!(parse_args(&["--bogus"]).is_err());
        assert!(parse_args(&["auth", "bogus"]).is_err());
    }

    #[test]
    fn parses_env_subcommands() {
        let env = |list: &[&str]| match parse_args(&[&["env"], list].concat()) {
            Ok(Command::Env(command)) => command,
            other => panic!("{other:?}"),
        };
        assert_eq!(env(&[]), EnvCommand::Show);
        assert_eq!(
            env(&["create", "work"]),
            EnvCommand::Create {
                name: "work".into()
            }
        );
        assert_eq!(
            env(&["delete", "work", "--yes"]),
            EnvCommand::Delete {
                name: "work".into(),
                yes: true
            }
        );
        assert_eq!(env(&["allow"]), EnvCommand::Allow { dir: None });
        assert_eq!(
            env(&["var", "set", "AWS_PROFILE", "work"]),
            EnvCommand::SetVar {
                name: "AWS_PROFILE".into(),
                value: "work".into()
            }
        );
        assert_eq!(
            env(&["secret", "set", "GH_TOKEN", "--stdin"]),
            EnvCommand::SetSecret {
                name: "GH_TOKEN".into(),
                stdin: true
            }
        );
        assert!(parse_args(&["env", "bogus"]).is_err());
    }

    #[test]
    fn env_is_taken_out_of_any_command() {
        let args = |list: &[&str]| list.iter().map(|a| a.to_string()).collect::<Vec<_>>();
        assert_eq!(
            split_env(args(&["auth", "--env", "work", "set", "groq"])),
            Ok((Some("work".into()), args(&["auth", "set", "groq"])))
        );
        assert_eq!(
            split_env(args(&["--env=home", "-c"])),
            Ok((Some("home".into()), args(&["-c"])))
        );
        assert_eq!(split_env(args(&["-c"])), Ok((None, args(&["-c"]))));
        assert!(split_env(args(&["--env"])).is_err());
    }

    #[test]
    fn parses_model_options_and_subcommands() {
        assert_eq!(
            parse_args(&["-m", "x/y:free", "--provider", "openrouter"]),
            Ok(Command::Run(RunOptions {
                model: Some("x/y:free".into()),
                provider: Some("openrouter".into()),
                ..RunOptions::default()
            }))
        );
        assert!(parse_args(&["--model"]).is_err());
        assert_eq!(
            parse_args(&["model"]),
            Ok(Command::Model(ModelCommand::Pick))
        );
        assert_eq!(
            parse_args(&["model", "show"]),
            Ok(Command::Model(ModelCommand::Show))
        );
        assert_eq!(
            parse_args(&["model", "set", "claude-opus-5-5", "--provider", "anthropic"]),
            Ok(Command::Model(ModelCommand::Set {
                model: "claude-opus-5-5".into(),
                provider: Some("anthropic".into()),
            }))
        );
        assert!(parse_args(&["model", "set"]).is_err());
        assert_eq!(
            parse_args(&["model", "list", "--all"]),
            Ok(Command::Model(ModelCommand::List { all: true }))
        );
        assert_eq!(
            parse_args(&["model", "unset"]),
            Ok(Command::Model(ModelCommand::Unset))
        );
        assert!(parse_args(&["model", "bogus"]).is_err());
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
