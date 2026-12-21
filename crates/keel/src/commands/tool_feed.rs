//! The tools a running agent starts, read from its `attempt-<n>.jsonl`
//! as pi writes it: one line per tool for `--verbose`, the live
//! renderer's running row (its last tool) and the count a finished step
//! reports (spec, "Leer el jsonl de pi en directo").

use serde::Deserialize;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::SystemTime;

/// One tool an agent started (`tool_execution_start` in pi's json stream).
#[derive(Clone)]
pub(crate) struct ToolStart {
    pub name: String,
    pub args: String,
}

/// One `tool_execution_start` line of pi's json stream, with `args`'s
/// fields in the order pi wrote them (serde_json's map is sorted; pi's
/// argument order is the readable one).
#[derive(Deserialize)]
struct ToolStartLine {
    /// pi's event type: only `tool_execution_start` starts a tool (a
    /// `tool_execution_end` also carries a `toolName`).
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "toolName")]
    tool_name: String,
    #[serde(default)]
    args: OrderedArgs,
}

/// A JSON object's fields in written order: the custom deserializer
/// that keeps pi's key order without the `preserve_order` feature.
#[derive(Default)]
struct OrderedArgs(Vec<(String, serde_json::Value)>);

impl<'de> serde::Deserialize<'de> for OrderedArgs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OrderedArgs;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a map")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<OrderedArgs, A::Error> {
                let mut out = Vec::new();
                while let Some((key, value)) = map.next_entry()? {
                    out.push((key, value));
                }
                Ok(OrderedArgs(out))
            }
        }
        d.deserialize_map(Visitor)
    }
}

/// Reads a growing `attempt-<n>.jsonl` from where it last stopped.
pub(crate) struct ToolFeed {
    path: PathBuf,
    offset: u64,
    partial: String,
    /// The length and modification time of an earlier pass's file, left
    /// unread until the file changes (see `after_current`).
    stale: Option<(u64, Option<SystemTime>)>,
}

impl ToolFeed {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            offset: 0,
            partial: String::new(),
            stale: None,
        }
    }

    /// A feed that leaves the file as it is now unread: it is an earlier
    /// pass's (a relaunch after a question starts before pi rewrites
    /// attempt-1.jsonl, a writer step maybe minutes before). Once its
    /// length or modification time differs, pi has rewritten it, and it
    /// is read from 0 — however far the new pass grew by then.
    pub(crate) fn after_current(path: PathBuf) -> Self {
        let stale = std::fs::metadata(&path)
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        Self {
            stale,
            ..Self::new(path)
        }
    }

    /// The tools started since the last call, in order. A file shorter
    /// than what was read (a relaunch rewrote it) is read again from 0; a
    /// missing file yields none.
    pub(crate) fn read(&mut self) -> Vec<ToolStart> {
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            self.partial.clear();
            // Whatever file appears next is not the earlier pass's.
            self.stale = None;
            return Vec::new();
        };
        let meta = file.metadata().ok();
        let len = meta.as_ref().map_or(0, |m| m.len());
        if let Some(stale) = self.stale {
            if (len, meta.and_then(|m| m.modified().ok())) == stale {
                return Vec::new();
            }
            self.stale = None;
        }
        // A relaunch after a question rewrites attempt-1.jsonl shorter
        // than what the first pass read: start over from the top.
        if len < self.offset {
            self.offset = 0;
            self.partial.clear();
        }
        if file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut tail = String::new();
        if file.read_to_string(&mut tail).is_err() {
            return Vec::new();
        }
        self.offset += tail.len() as u64;
        self.partial.push_str(&tail);
        // The complete lines are tools; what is left is half a line pi is
        // still writing, kept for the next call. A line that is not a
        // tool start (pi's message updates are large) is skipped before
        // it is parsed — the ticker reads under a lock.
        let mut chunks = self.partial.split('\n').collect::<Vec<_>>();
        let rest = chunks.pop().unwrap_or_default();
        let mut out = Vec::new();
        for line in chunks {
            if line.contains("tool_execution_start")
                && let Some(tool) = parse_tool_start(line)
            {
                out.push(tool);
            }
        }
        self.partial = rest.to_string();
        out
    }
}

/// One jsonl line as the tool it starts: `tool_execution_start` with a
/// `toolName` and its `args`.
fn parse_tool_start(line: &str) -> Option<ToolStart> {
    let ev: ToolStartLine = serde_json::from_str(line).ok()?;
    if ev.kind != "tool_execution_start" {
        return None;
    }
    Some(ToolStart {
        args: tool_args(&ev.tool_name, &ev.args.0),
        name: ev.tool_name,
    })
}

/// A tool's arguments on one line: bash's `command`, else the string and
/// number values of `args` in pi's order, joined by a space (unclipped,
/// unredacted).
pub(crate) fn tool_args(name: &str, args: &[(String, serde_json::Value)]) -> String {
    if name == "bash"
        && let Some(serde_json::Value::String(command)) = args
            .iter()
            .find(|(key, _)| key == "command")
            .map(|(_, v)| v)
    {
        return command.to_string();
    }
    args.iter()
        .filter_map(|(_, value)| match value {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn line(name: &str, args: &str) -> String {
        format!("{{\"type\":\"tool_execution_start\",\"toolName\":\"{name}\",\"args\":{args}}}\n")
    }

    #[test]
    fn reads_only_what_was_appended_and_restarts_on_a_shorter_file() {
        let dir = std::env::temp_dir().join(format!("keel-feed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("attempt-1.jsonl");
        std::fs::write(&path, line("bash", r#"{"command":"rg rc"}"#)).unwrap();
        let mut feed = ToolFeed::new(path.clone());
        let first = feed.read();
        assert_eq!(
            (first[0].name.as_str(), first[0].args.as_str()),
            ("bash", "rg rc")
        );
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        // half a line, then the rest: only the complete line counts
        write!(
            f,
            "{{\"type\":\"tool_execution_start\",\"toolName\":\"read\","
        )
        .unwrap();
        assert!(feed.read().is_empty());
        writeln!(f, "\"args\":{{\"path\":\"src/a.rs\"}}}}").unwrap();
        assert_eq!(feed.read()[0].args, "src/a.rs");
        std::fs::write(&path, line("ls", r#"{"path":"."}"#)).unwrap();
        assert_eq!(feed.read()[0].name, "ls");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_missing_file_yields_no_tools() {
        let mut feed = ToolFeed::new(PathBuf::from("/nonexistent-keel-feed/attempt-1.jsonl"));
        assert!(feed.read().is_empty());
    }

    #[test]
    fn args_are_bash_command_else_the_strings_and_numbers_joined() {
        use serde_json::json;
        let pairs = |pairs: &[(&str, serde_json::Value)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            tool_args("bash", &pairs(&[("command", json!("rg token"))])),
            "rg token"
        );
        assert_eq!(
            tool_args(
                "edit",
                &pairs(&[
                    ("path", json!("src/a.rs")),
                    ("offset", json!(10)),
                    ("limit", json!(50)),
                ])
            ),
            "src/a.rs 10 50"
        );
        // Nested values, booleans and nulls are not shown.
        assert_eq!(
            tool_args(
                "edit",
                &pairs(&[
                    ("opts", json!({"x": 1})),
                    ("b", json!(true)),
                    ("n", json!(null))
                ])
            ),
            ""
        );
    }

    #[test]
    fn a_tool_start_line_keeps_pi_argument_order() {
        let tool = parse_tool_start(
            "{\"type\":\"tool_execution_start\",\"toolName\":\"edit\",\"args\":{\"path\":\"src/a.rs\",\"offset\":10,\"limit\":50}}",
        )
        .unwrap();
        assert_eq!(tool.name, "edit");
        assert_eq!(tool.args, "src/a.rs 10 50");
    }
}
