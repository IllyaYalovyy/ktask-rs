//! The coding-agent CLIs: how to start one turn and how to read what it reports.
use crate::{files::Model, process::Command, watch::uptime};
use anyhow::{Result, bail};
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    Claude,
    Codex,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Write,
    Read,
    PromptOnly,
}

impl Provider {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "claude" => Ok(Self::Claude),
            "codex" => Ok(Self::Codex),
            _ => bail!("The provider {name} is not supported. Use claude or codex."),
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }

    pub fn sign_in(self) -> &'static str {
        match self {
            Self::Claude => "run `claude` and use /login",
            Self::Codex => "run `codex login`",
        }
    }

    /// The arguments of one turn. The prompt is written to its standard input. The sandbox that
    /// ktask-mk4 starts it in decides what can be written, so the CLIs' own write limits are off.
    pub fn args(
        self,
        model: &Model,
        session: Option<&str>,
        access: Access,
        schema: &str,
        schema_file: &Path,
    ) -> Vec<String> {
        let mut args: Vec<String> = Vec::new();
        let mut add = |values: &[&str]| args.extend(values.iter().map(|v| v.to_string()));
        match self {
            Self::Claude => {
                add(&["-p", "--output-format", "stream-json", "--verbose"]);
                add(&["--model", &model.model, "--json-schema", schema]);
                // No personal hooks, plugins or servers: a turn depends on the project only.
                let sources = if access == Access::PromptOnly {
                    ""
                } else {
                    "project,local"
                };
                add(&["--strict-mcp-config", "--setting-sources", sources]);
                add(&["--permission-mode", "bypassPermissions"]);
                match access {
                    Access::PromptOnly => add(&["--tools", ""]),
                    Access::Read => add(&["--tools", "Read,Grep,Glob,Bash"]),
                    Access::Write => {}
                }
                if let Some(effort) = &model.effort {
                    add(&["--effort", effort]);
                }
                if let Some(session) = session {
                    add(&["--resume", session]);
                }
            }
            Self::Codex => {
                let sandbox = if access == Access::Write {
                    "danger-full-access"
                } else {
                    "read-only"
                };
                add(&["exec", "--json", "--ignore-user-config", "--ignore-rules"]);
                add(&["-m", &model.model, "-c", "approval_policy=\"never\""]);
                add(&["-c", &format!("sandbox_mode=\"{sandbox}\"")]);
                add(&["-c", "features.multi_agent=false"]);
                if access == Access::PromptOnly {
                    add(&[
                        "-c",
                        "features.shell_tool=false",
                        "-c",
                        "features.unified_exec=false",
                        "-c",
                        "web_search=\"disabled\"",
                    ]);
                }
                add(&["--output-schema", &schema_file.to_string_lossy()]);
                if let Some(effort) = &model.effort {
                    add(&["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
                }
                if let Some(session) = session {
                    add(&["resume", session]);
                }
                add(&["-"]);
            }
        }
        args
    }
}

/// Tokens of one turn: new input, input read from the cache, and output.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: i64,
    pub cached: i64,
    pub output: i64,
}

/// What a turn has reported so far.
#[derive(Debug)]
pub struct Report {
    provider: Provider,
    pub session: Option<String>,
    pub answer: Option<String>,
    pub completed: bool,
    pub usage: Usage,
    /// How much the model had in view at its last call, if the provider says.
    pub context: i64,
    /// Set when the provider refuses work until a time (0 if it names none).
    pub limited_until: Option<i64>,
    pub error: String,
    /// The last line it wrote beside its answer: usually a mere warning, but all there is to tell
    /// when it ends without a word on what went wrong.
    pub last_words: String,
    /// The commands it waits for, oldest first.
    pub commands: Vec<Command>,
}

impl Report {
    pub fn new(provider: Provider) -> Self {
        Self {
            provider,
            session: None,
            answer: None,
            completed: false,
            usage: Usage::default(),
            context: 0,
            limited_until: None,
            error: String::new(),
            last_words: String::new(),
            commands: Vec::new(),
        }
    }

    fn started(&mut self, id: &Value, text: &Value) {
        self.commands.push(Command {
            id: string(id),
            text: string(text),
            since: Some(uptime()),
        });
    }

    fn ended(&mut self, id: &Value) {
        self.commands.retain(|c| Some(c.id.as_str()) != id.as_str());
    }

    /// Reads one line of output and returns what a person should see of it.
    pub fn line(&mut self, line: &str) -> String {
        match serde_json::from_str::<Value>(line) {
            Ok(value) => match self.provider {
                Provider::Claude => self.claude(&value),
                Provider::Codex => self.codex(&value),
            },
            Err(_) => {
                self.fail(line);
                line.to_owned()
            }
        }
    }

    /// Notes an error in the provider's own words; a usage limit is recognised from them.
    pub fn fail(&mut self, text: &str) {
        if text.trim().is_empty() {
            return;
        }
        let lower = text.to_lowercase();
        let limits = [
            "rate limit",
            "rate_limit",
            "usage limit",
            "too many requests",
        ];
        // "You've hit your limit", or with a model's name: "You've hit your Opus limit".
        let hit = lower
            .split_once("hit your ")
            .is_some_and(|(_, rest)| rest.split_whitespace().take(3).any(|w| w == "limit"));
        if hit || limits.iter().any(|words| lower.contains(words)) {
            self.limited_until.get_or_insert(0);
        }
        self.error = text.chars().take(600).collect();
    }

    pub fn signed_out(&self) -> bool {
        let lower = self.error.to_lowercase();
        [
            "not logged in",
            "/login",
            "authentication",
            "invalid api key",
            "unauthorized",
            "log in again",
            "sign in again",
        ]
        .iter()
        .any(|words| lower.contains(words))
    }

    fn claude(&mut self, value: &Value) -> String {
        match value["type"].as_str().unwrap_or_default() {
            "system" if value["subtype"] == "init" => {
                self.session = value["session_id"].as_str().map(str::to_owned);
                String::new()
            }
            "system" if value["subtype"] == "api_retry" => format!(
                "▸ No answer from the provider. Trying again, {} of {}.",
                value["attempt"], value["max_retries"]
            ),
            "assistant" | "user" => {
                let usage = &value["message"]["usage"];
                if usage.is_object() {
                    self.context = [
                        "input_tokens",
                        "cache_read_input_tokens",
                        "cache_creation_input_tokens",
                        "output_tokens",
                    ]
                    .iter()
                    .filter_map(|name| usage[name].as_i64())
                    .sum();
                }
                for block in items(&value["message"]["content"]) {
                    match block["type"].as_str() {
                        Some("tool_use") if block["name"] == "Bash" => {
                            self.started(&block["id"], &block["input"]["command"]);
                        }
                        Some("tool_result") => self.ended(&block["tool_use_id"]),
                        _ => {}
                    }
                }
                items(&value["message"]["content"])
                    .filter_map(|block| match block["type"].as_str()? {
                        "text" => Some(string(&block["text"])),
                        "tool_use" if block["name"] != "StructuredOutput" => Some(format!(
                            "▸ {} {}",
                            string(&block["name"]),
                            tool(&block["input"])
                        )),
                        "tool_result" => Some(indent(&match &block["content"] {
                            Value::String(text) => text.clone(),
                            parts => items(parts).map(|p| string(&p["text"])).collect(),
                        })),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            "rate_limit_event" if value["rate_limit_info"]["status"] == "rejected" => {
                self.limited_until = value["rate_limit_info"]["resetsAt"].as_i64().or(Some(0));
                String::new()
            }
            "result" => {
                let usage = &value["usage"];
                let count = |name: &str| usage[name].as_i64().unwrap_or(0);
                self.usage = Usage {
                    input: count("input_tokens") + count("cache_creation_input_tokens"),
                    cached: count("cache_read_input_tokens"),
                    output: count("output_tokens"),
                };
                let answer = match &value["structured_output"] {
                    Value::Null => string(&value["result"]),
                    structured => structured.to_string(),
                };
                if value["is_error"] == true || value["subtype"] != "success" {
                    self.fail(&format!("{} {answer}", string(&value["subtype"])));
                    return self.error.clone();
                }
                self.completed = true;
                // An earlier refusal no longer matters once the turn has finished.
                self.limited_until = None;
                self.answer = Some(answer);
                String::new()
            }
            _ => String::new(),
        }
    }

    fn codex(&mut self, value: &Value) -> String {
        let item = &value["item"];
        match (
            value["type"].as_str().unwrap_or_default(),
            item["type"].as_str(),
        ) {
            ("thread.started", _) => {
                self.session = value["thread_id"].as_str().map(str::to_owned);
                String::new()
            }
            ("turn.completed", _) => {
                let count = |name: &str| value["usage"][name].as_i64().unwrap_or(0);
                let cached = count("cached_input_tokens");
                self.usage = Usage {
                    input: count("input_tokens") - cached,
                    cached,
                    output: count("output_tokens"),
                };
                self.completed = true;
                self.limited_until = None;
                String::new()
            }
            ("turn.failed" | "error", _) => {
                let text = [&value["error"]["message"], &value["message"]]
                    .into_iter()
                    .find_map(|v| v.as_str().map(str::to_owned))
                    .unwrap_or_else(|| value.to_string());
                self.fail(&text);
                text
            }
            ("item.completed", Some("agent_message")) => {
                let text = string(&item["text"]);
                self.answer = Some(text.clone());
                if text.starts_with('{') {
                    String::new()
                } else {
                    text
                }
            }
            ("item.started", Some("command_execution")) => {
                self.started(&item["id"], &item["command"]);
                String::new()
            }
            ("item.completed", Some("command_execution")) => {
                self.ended(&item["id"]);
                format!(
                    "▸ {}\n{}",
                    string(&item["command"]),
                    indent(&string(&item["aggregated_output"]))
                )
            }
            ("item.completed", Some("file_change")) => format!(
                "▸ Edit {}",
                items(&item["changes"])
                    .map(|c| string(&c["path"]))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            ("item.completed", _) => string(&item["text"]),
            _ => String::new(),
        }
    }
}

fn items(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// What a tool was asked to do: its command, path or pattern.
fn tool(input: &Value) -> String {
    ["command", "file_path", "pattern", "description"]
        .iter()
        .find_map(|name| input[name].as_str())
        .map_or_else(
            || input.to_string().chars().take(200).collect(),
            str::to_owned,
        )
}

/// The start of a tool's output. The complete output stays in the raw transcript.
fn indent(text: &str) -> String {
    const SHOWN: usize = 12;
    let mut lines: Vec<String> = text.lines().take(SHOWN).map(|l| format!("  {l}")).collect();
    let more = text.lines().count().saturating_sub(SHOWN);
    if more > 0 {
        lines.push(format!("  … {more} more lines"));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_reports_session_answer_and_tokens() {
        let mut report = Report::new(Provider::Claude);
        report.line(r#"{"type":"system","subtype":"init","session_id":"s1"}"#);
        let shown = report.line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"make"}}]}}"#);
        assert_eq!(shown, "▸ Bash make");
        let shown = report.line(r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"error":"unknown"}"#);
        assert_eq!(
            shown,
            "▸ No answer from the provider. Trying again, 2 of 10."
        );
        report.line(r#"{"type":"result","subtype":"success","is_error":false,"structured_output":{"a":1},"total_cost_usd":0.5,"usage":{"input_tokens":2,"cache_creation_input_tokens":3,"cache_read_input_tokens":7,"output_tokens":4}}"#);
        assert!(report.completed);
        assert_eq!(report.session.as_deref(), Some("s1"));
        assert_eq!(report.answer.as_deref(), Some(r#"{"a":1}"#));
        assert_eq!(
            report.usage,
            Usage {
                input: 5,
                cached: 7,
                output: 4,
            }
        );
    }

    #[test]
    fn both_tell_which_command_they_wait_for() {
        let mut claude = Report::new(Provider::Claude);
        let mut codex = Report::new(Provider::Codex);
        claude.line(r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"a","name":"Read","input":{"file_path":"x"}},{"type":"tool_use","id":"b","name":"Bash","input":{"command":"make"}}]}}"#);
        codex.line(r#"{"type":"item.started","item":{"id":"b","type":"command_execution","command":"make"}}"#);
        for report in [&claude, &codex] {
            let waits: Vec<&str> = report.commands.iter().map(|c| c.text.as_str()).collect();
            assert_eq!(waits, ["make"]);
        }
        claude.line(r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"b","content":"ok"}]}}"#);
        codex.line(r#"{"type":"item.completed","item":{"id":"b","type":"command_execution","command":"make","aggregated_output":"ok"}}"#);
        assert!(claude.commands.is_empty() && codex.commands.is_empty());
    }

    #[test]
    fn codex_counts_cached_input_once() {
        let mut report = Report::new(Provider::Codex);
        report.line(r#"{"type":"thread.started","thread_id":"t1"}"#);
        report.line(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"{\"a\":1}"}}"#,
        );
        report.line(r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":8,"output_tokens":1}}"#);
        assert_eq!((report.usage.input, report.usage.cached), (2, 8));
        assert!(report.completed);
    }

    #[test]
    fn limits_and_lost_logins_are_told_apart() {
        let mut report = Report::new(Provider::Claude);
        report.line(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1234}}"#);
        assert_eq!(report.limited_until, Some(1234));
        let mut report = Report::new(Provider::Codex);
        report.line(r#"{"type":"error","message":"Please sign in again"}"#);
        assert!(report.signed_out() && report.limited_until.is_none());
        let mut report = Report::new(Provider::Claude);
        report.fail("You've hit your Fable limit · resets Dec 20, 3pm");
        assert_eq!(report.limited_until, Some(0));
    }
}
