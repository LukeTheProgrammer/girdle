//! Saving conversations to disk and loading them back.
//!
//! Each session is one JSON Lines file. The first line describes the session; every line
//! after it is one message, written the moment it joins the conversation. The file is only
//! ever appended to, which matches how the API wants the history treated: messages already
//! sent are never edited.
//!
//! ```text
//! {"type":"session","version":1,"id":"20261205-054012","created":1796449212,"cwd":"/src/app","model":"claude-opus-5-5"}
//! {"type":"message","message":{"role":"user","content":[{"type":"text","text":"fix the build"}]}}
//! {"type":"message","message":{"role":"assistant","content":[...]}}
//! ```
//!
//! Sessions live in `$GIRDLE_HOME/sessions`, where `GIRDLE_HOME` defaults to
//! `$XDG_DATA_HOME/girdle` or `~/.local/share/girdle`.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::anthropic::{ContentBlock, Message, Role};

const FORMAT_VERSION: u32 = 1;

/// One line of a session file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Line {
    Session(SessionHeader),
    Message { message: Message },
}

/// What a session file says about itself on its first line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionHeader {
    pub version: u32,
    pub id: String,
    /// Seconds since the Unix epoch.
    pub created: u64,
    /// The working directory the session started in.
    pub cwd: PathBuf,
    pub model: String,
}

/// The folder that holds session files.
#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

/// A saved session, as listed by [`SessionStore::list`].
#[derive(Debug, Clone)]
pub struct SessionInfo {
    pub header: SessionHeader,
    pub path: PathBuf,
    pub message_count: usize,
    /// The first thing the user said, for telling sessions apart.
    pub first_message: Option<String>,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        SessionStore { dir: dir.into() }
    }

    /// Where sessions were saved before environments, from `GIRDLE_HOME`, `XDG_DATA_HOME`
    /// or `HOME`. Only read when moving them into an environment.
    pub fn legacy() -> Option<Self> {
        let env = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        let home = env("GIRDLE_HOME")
            .map(PathBuf::from)
            .or_else(|| env("XDG_DATA_HOME").map(|dir| PathBuf::from(dir).join("girdle")))
            .or_else(|| env("HOME").map(|dir| PathBuf::from(dir).join(".local/share/girdle")))?;
        Some(SessionStore::new(home.join("sessions")))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Starts a new session. Its file is created when the first message is saved, so a
    /// session the user quits without using leaves nothing behind.
    pub fn create(&self, cwd: impl Into<PathBuf>, model: impl Into<String>) -> Session {
        let created = unix_now();
        let base = session_id(created);
        let mut id = base.clone();
        let mut n = 2;
        while self.path_for(&id).exists() {
            id = format!("{base}-{n}");
            n += 1;
        }
        Session {
            path: self.path_for(&id),
            pending_header: Some(SessionHeader {
                version: FORMAT_VERSION,
                id: id.clone(),
                created,
                cwd: cwd.into(),
                model: model.into(),
            }),
            id,
            file: None,
        }
    }

    /// Finds a session by id, or by the path of its file.
    pub fn find(&self, id_or_path: &str) -> Option<PathBuf> {
        let as_path = PathBuf::from(id_or_path);
        if as_path.is_file() {
            return Some(as_path);
        }
        let path = self.path_for(id_or_path);
        path.is_file().then_some(path)
    }

    /// Every readable session, newest first.
    pub fn list(&self) -> std::io::Result<Vec<SessionInfo>> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(err),
        };
        let mut sessions: Vec<SessionInfo> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
            .filter_map(|path| read_info(&path))
            .collect();
        sessions.sort_by(|a, b| {
            (b.header.created, &b.header.id).cmp(&(a.header.created, &a.header.id))
        });
        Ok(sessions)
    }

    /// The newest session started in `cwd`.
    pub fn latest_in(&self, cwd: &Path) -> std::io::Result<Option<SessionInfo>> {
        Ok(self.list()?.into_iter().find(|info| info.header.cwd == cwd))
    }

    fn path_for(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.jsonl"))
    }
}

/// An open session file that messages are appended to.
#[derive(Debug)]
pub struct Session {
    id: String,
    path: PathBuf,
    /// For a new session: the header to write when the file is created.
    pending_header: Option<SessionHeader>,
    file: Option<File>,
}

impl Session {
    /// Opens a saved session to continue it. Returns the session and its messages.
    ///
    /// A last line cut off by a crash is ignored. If the conversation ends with tool calls
    /// that never got results, results saying so are added, because the API rejects a tool
    /// call without one.
    pub fn open(path: impl Into<PathBuf>) -> std::io::Result<(Session, Vec<Message>)> {
        let path = path.into();
        let (header, mut messages) = read_file(&path)?;
        let mut session = Session {
            id: header.id,
            file: Some(OpenOptions::new().append(true).open(&path)?),
            path,
            pending_header: None,
        };

        if let Some(repair) = answer_dangling_tool_calls(&messages) {
            session.append(&repair)?;
            messages.push(repair);
        }
        Ok((session, messages))
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True once at least one message has been written.
    pub fn is_saved(&self) -> bool {
        self.file.is_some()
    }

    /// Appends a message, creating the file first if this is a new session.
    pub fn append(&mut self, message: &Message) -> std::io::Result<()> {
        let file = match &mut self.file {
            Some(file) => file,
            None => {
                if let Some(parent) = self.path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                let mut file = OpenOptions::new()
                    .create_new(true)
                    .append(true)
                    .open(&self.path)?;
                if let Some(header) = self.pending_header.take() {
                    write_line(&mut file, &Line::Session(header))?;
                }
                self.file.insert(file)
            }
        };
        write_line(
            file,
            &Line::Message {
                message: message.clone(),
            },
        )
    }
}

fn write_line(file: &mut File, line: &Line) -> std::io::Result<()> {
    let mut json = serde_json::to_string(line)?;
    json.push('\n');
    // One write per line, so a crash leaves at most one partial line at the end.
    file.write_all(json.as_bytes())?;
    file.flush()
}

fn read_file(path: &Path) -> std::io::Result<(SessionHeader, Vec<Message>)> {
    let reader = BufReader::new(File::open(path)?);
    let mut header = None;
    let mut messages = Vec::new();
    for line in reader.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Line>(&line) {
            Ok(Line::Session(found)) => header = Some(found),
            Ok(Line::Message { message }) => messages.push(message),
            // Most likely the last line, cut off by a crash: stop reading there.
            Err(_) => break,
        }
    }
    let header = header.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("{} is not a Girdle session file", path.display()),
        )
    })?;
    Ok((header, messages))
}

fn read_info(path: &Path) -> Option<SessionInfo> {
    let (header, messages) = read_file(path).ok()?;
    let first_message = messages
        .iter()
        .filter(|message| message.role == Role::User)
        .flat_map(|message| &message.content)
        .find_map(|block| match block {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        });
    Some(SessionInfo {
        header,
        path: path.to_owned(),
        message_count: messages.len(),
        first_message,
    })
}

/// If the last message is an assistant message with tool calls, returns a user message
/// that answers each of them as not run.
fn answer_dangling_tool_calls(messages: &[Message]) -> Option<Message> {
    let last = messages.last().filter(|m| m.role == Role::Assistant)?;
    let results: Vec<ContentBlock> = last
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: "Not run: the session ended before this call ran.".to_owned(),
                is_error: true,
            }),
            _ => None,
        })
        .collect();
    (!results.is_empty()).then_some(Message {
        role: Role::User,
        content: results,
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// A session id from a Unix time, such as `20261205-054012` (UTC).
fn session_id(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let secs = unix_secs % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

/// Converts days since 1970-01-01 to a (year, month, day) date.
/// From Howard Hinnant's `civil_from_days`: <https://howardhinnant.github.io/date_algorithms.html>.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // day of era, 0..=146096
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // year of era
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // day of year, March-based
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn assistant_calling(id: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.into(),
                name: "bash".into(),
                input: json!({ "command": "ls" }),
            }],
        }
    }

    #[test]
    fn ids_are_utc_timestamps() {
        assert_eq!(session_id(0), "19700101-000000");
        assert_eq!(session_id(1_796_449_212), "20261205-054012");
        assert_eq!(session_id(951_782_400), "20000229-000000"); // a leap day
    }

    #[test]
    fn file_is_created_on_first_message_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let mut session = store.create("/work", "model-x");
        assert!(!session.path().exists());

        session.append(&Message::user_text("hello")).unwrap();
        session
            .append(&Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "hi".into() }],
            })
            .unwrap();
        assert!(session.is_saved());

        let (reopened, messages) = Session::open(session.path()).unwrap();
        assert_eq!(reopened.id(), session.id());
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0], Message::user_text("hello"));
    }

    #[test]
    fn a_cut_off_last_line_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = SessionStore::new(dir.path()).create("/work", "m");
        session.append(&Message::user_text("one")).unwrap();
        let mut file = OpenOptions::new()
            .append(true)
            .open(session.path())
            .unwrap();
        file.write_all(b"{\"type\":\"message\",\"mess").unwrap();

        let (_, messages) = Session::open(session.path()).unwrap();
        assert_eq!(messages, vec![Message::user_text("one")]);
    }

    #[test]
    fn dangling_tool_calls_get_results_on_open() {
        let dir = tempfile::tempdir().unwrap();
        let mut session = SessionStore::new(dir.path()).create("/work", "m");
        session.append(&Message::user_text("go")).unwrap();
        session.append(&assistant_calling("toolu_1")).unwrap();

        let (_, messages) = Session::open(session.path()).unwrap();
        assert_eq!(messages.len(), 3);
        assert!(matches!(
            &messages[2].content[0],
            ContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "toolu_1"
        ));
        // The repair was saved, so opening again does not add a second one.
        let (_, again) = Session::open(session.path()).unwrap();
        assert_eq!(again.len(), 3);
    }

    #[test]
    fn lists_newest_first_and_finds_the_latest_per_directory() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let write = |id: &str, created: u64, cwd: &str, text: &str| {
            let mut session = store.create(cwd, "m");
            session.path = store.path_for(id);
            session.id = id.into();
            let header = session.pending_header.as_mut().unwrap();
            header.id = id.into();
            header.created = created;
            session.append(&Message::user_text(text)).unwrap();
        };
        write("a", 100, "/one", "first");
        write("b", 300, "/two", "second");
        write("c", 200, "/one", "third");

        let list = store.list().unwrap();
        let ids: Vec<&str> = list.iter().map(|info| info.header.id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a"]);
        assert_eq!(list[0].first_message.as_deref(), Some("second"));

        let latest = store.latest_in(Path::new("/one")).unwrap().unwrap();
        assert_eq!(latest.header.id, "c");
        assert_eq!(store.find("c"), Some(store.path_for("c")));
        assert_eq!(store.find("missing"), None);
    }
}
