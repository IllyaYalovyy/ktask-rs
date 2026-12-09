//! Claude Code and OpenCode adapters, driven through the real binary with fake CLIs that
//! emit each provider's own event format. The fake reads its scenario from $HOME/agent-mode.
use super::*;

const CLAUDE: &str = r#"#!/bin/sh
mode=$(cat "$HOME/agent-mode" 2>/dev/null || echo normal)
model=unknown
session=""
args="$*"
while [ "$#" -gt 0 ]; do
 case "$1" in --model) shift; model="$1";; --resume) shift; session="$1";; esac
 shift
done
prompt=$(cat)
packet=$(printf '%s\n' "$prompt" | sed -n 's/^Read-only index directory: //p' | head -n 1)
if [ -n "$packet" ]; then
 context=$(cat "$packet/workflow.txt")
 prompt="$prompt
$context"
fi
printf '%s|%s|%s\n' "$model" "$session" "$args" >> "$HOME/claude-calls"
[ -n "$session" ] || session="claude-$model-$$"
printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$session"
if [ "$mode" = dependency ] && [ "$model" = execution ] && [ ! -f "$HOME/dependency-requested" ]; then
 callback=$(printf '%s\n' "$prompt" | sed -n 's/.*request it once: \(.*\) --kind executable.*/\1/p')
 [ -n "$callback" ] || exit 31
 touch "$HOME/dependency-requested"
 eval "$callback --kind executable --item missing-runtime-tool --version 1.2.3 --version-reason 'Fixture check requires runtime API 1.2.3' --scope task --stage execution --reproduction 'tool: command not found'" > "$HOME/dependency-receipt" || exit 32
 exec sleep infinity
fi
case "$mode" in
 rate) printf '%s\n' '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":4102444800}}' '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"You have hit your limit"}'; exit 1;;
 fail) echo 'API Error: 500 upstream' >&2; exit 1;;
 held) if [ "$model" = execution ]; then exec sleep infinity; fi;;
esac
reply() {
 printf '{"type":"result","subtype":"success","is_error":false,"result":"","structured_output":%s,"total_cost_usd":0.0123,"usage":{"input_tokens":100,"cache_read_input_tokens":40,"cache_creation_input_tokens":7,"output_tokens":10}}\n' "$1"
 exit 0
}
case "$prompt" in *"Resolve this execution blocker as the task's remediator"*)
 if printf '%s\n' "$prompt" | grep -q '^Current probe output: OK:'; then
  reply '{"decision":{"action":"met","reason":"The runtime is installed."}}'
 fi
 if printf '%s\n' "$prompt" | grep -q '^Current probe output:.*cannot enforce Agent network Off'; then
  reply '{"decision":{"action":"ask","reason":"Claude Code cannot enforce Agent network Off for writable work. Stop so you can choose a compatible execution model.","step":"Run ktask stop 1.","versions":"Not versioned"}}'
 fi
 reply '{"decision":{"action":"ask","reason":"The runtime is missing and the task requires it.","step":"Install the runtime on PATH.","versions":"1.2.3 or newer"}}';;
esac
case "$prompt" in *"You are the remediator"*)
 reply '{"judgment":{"action":"repair","plan":"Write verified to result.txt","reason":"The boundary was missing"}}';;
esac
if [ "$model" = validation ] && [ -f "$HOME/review-failed" ] && [ ! -f "$HOME/blocker-confirmed" ]; then
 touch "$HOME/blocker-confirmed"
 reply '{"outcome":"changes_requested","summary":"The boundary blocks","question":null,"direction":{"call":"improving","evidence":"The work is closer to done.","plan":null,"question":null},"criteria":[{"ordinal":1,"passed":false,"evidence":"Boundary fails"}],"findings":[{"severity":"critical","description":"result.txt:1: missing boundary; write verified"}]}'
fi
if [ "$mode" = question ] && [ "$model" = remediation ]; then
 reply '{"judgment":{"action":"escalate","reason":"Only the owner knows which content to use"}}'
fi
if [ "$mode" = question ]; then
 case "$prompt" in *"Human answer"*) :;; *) reply '{"outcome":"blocked","summary":"Need direction","question":"Which content?","criteria":[]}';; esac
fi
if [ "$mode" = review-once ] && [ "$model" = review ] && [ ! -f "$HOME/review-failed" ]; then
 touch "$HOME/review-failed"
 reply '{"outcome":"changes_requested","summary":"Fix the boundary","question":null,"direction":{"call":"improving","evidence":"The work is closer to done.","plan":null,"question":null},"criteria":[{"ordinal":1,"passed":false,"evidence":"Boundary fails"}],"findings":[{"severity":"critical","description":"result.txt:1: missing boundary; write verified"}]}'
fi
case "$model" in review|validation) printf tampered > result.txt 2>/dev/null; echo "$?" >> "$HOME/judge-writes";; esac
case "$model" in execution|remediation)
 printf '%s\n' '{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"printf verified > result.txt"}}]}}'
 printf 'verified\n' > result.txt
 printf '%s\n' '{"type":"user","message":{"content":[{"type":"tool_result","content":"wrote result.txt"}]}}';;
esac
reply '{"outcome":"complete","summary":"Verified result","question":null,"direction":{"call":"improving","evidence":"The work is closer to done.","plan":null,"question":null},"criteria":[{"ordinal":1,"passed":true,"evidence":"Inspected result.txt"}]}'
"#;

const OPENCODE: &str = r#"#!/bin/sh
mode=$(cat "$HOME/agent-mode" 2>/dev/null || echo normal)
model=unknown
session=""
auto=no
while [ "$#" -gt 0 ]; do
 case "$1" in -m) shift; model="${1#*/}";; --session) shift; session="$1";; --auto) auto=yes;; esac
 shift
done
prompt=$(cat)
packet=$(printf '%s\n' "$prompt" | sed -n 's/^Read-only index directory: //p' | head -n 1)
if [ -n "$packet" ]; then
 context=$(cat "$packet/workflow.txt")
 prompt="$prompt
$context"
fi
printf '%s|%s|auto=%s|%s\n' "$model" "$session" "$auto" "${OPENCODE_PERMISSION:-none}" >> "$HOME/opencode-calls"
[ -n "$session" ] || session="ses_$model$$"
ev() { printf '{"type":"%s","timestamp":1,"sessionID":"%s","part":%s}\n' "$1" "$session" "$2"; }
step() { ev step_finish "{\"reason\":\"$1\",\"cost\":0.01,\"tokens\":{\"input\":10,\"output\":5,\"reasoning\":1,\"cache\":{\"read\":100,\"write\":20}}}"; }
case "$mode" in rate)
 printf '{"type":"error","timestamp":1,"sessionID":"%s","error":{"name":"APIError","data":{"message":"Rate limit exceeded","statusCode":429,"responseHeaders":{"retry-after":"600"}}}}\n' "$session"
 exit 1;;
esac
case "$prompt" in *"JSON Schema"*) :;; *) echo 'schema missing from prompt' >&2; exit 3;; esac
ev step_start '{}'
if [ "$mode" = dependency ] && [ "$model" = execution ] && [ ! -f "$HOME/dependency-requested" ]; then
 callback=$(printf '%s\n' "$prompt" | sed -n 's/.*request it once: \(.*\) --kind executable.*/\1/p')
 [ -n "$callback" ] || exit 31
 touch "$HOME/dependency-requested"
 eval "$callback --kind executable --item missing-runtime-tool --version 1.2.3 --version-reason 'Fixture check requires runtime API 1.2.3' --scope task --stage execution --reproduction 'tool: command not found'" > "$HOME/dependency-receipt" || exit 32
 exec sleep infinity
fi
case "$prompt" in *"Resolve this execution blocker as the task's remediator"*)
 if printf '%s\n' "$prompt" | grep -q '^Current probe output: OK:'; then
  ev text '{"text":"{\"decision\":{\"action\":\"met\",\"reason\":\"The runtime is installed.\"}}"}'
 else
  ev text '{"text":"{\"decision\":{\"action\":\"ask\",\"reason\":\"The runtime is missing and the task requires it.\",\"step\":\"Install the runtime on PATH.\",\"versions\":\"1.2.3 or newer\"}}"}'
 fi
 step stop
 exit 0;;
esac
case "$model" in review|validation) printf tampered > result.txt 2>/dev/null; echo "$?" >> "$HOME/judge-writes";; esac
case "$model" in execution|remediation)
 ev tool_use '{"tool":"bash","state":{"status":"completed","input":{"command":"printf verified > result.txt"},"output":"wrote result.txt"}}'
 printf 'verified\n' > result.txt
 step tool-calls
 ev step_start '{}';;
esac
ev text '{"text":"```json\n{\"outcome\":\"complete\",\"summary\":\"Verified result\",\"question\":null,\"direction\":{\"call\":\"improving\",\"evidence\":\"The work is closer to done.\",\"plan\":null,\"question\":null},\"criteria\":[{\"ordinal\":1,\"passed\":true,\"evidence\":\"Inspected result.txt\"}]}\n```"}'
step stop
"#;

impl Fixture {
    fn agent(&self, provider: &str, script: &str, mode: &str) -> Result {
        let path = self.scratch.path().join("bin").join(provider);
        support::write_executable(&path, script)?;
        self.mode(mode)?;
        self.ok(&["init", "--agent-network", "on"])?;
        for role in ["execution", "review", "validation", "remediation"] {
            let model = if provider == "opencode" {
                format!("test/{role}")
            } else {
                role.into()
            };
            self.ok(&[
                "model-default",
                role,
                "--provider",
                provider,
                "--model",
                &model,
            ])?;
        }
        if provider == "claude" {
            // Ops and the planner have their own tests; here their provider is absent, so every
            // recorded call is one of these roles' turns.
            for role in ["ops", "planning"] {
                self.ok(&[
                    "model-default",
                    role,
                    "--provider",
                    "opencode",
                    "--model",
                    &format!("test/{role}"),
                ])?;
            }
        }
        Ok(())
    }

    fn mode(&self, mode: &str) -> Result {
        fs::write(self.scratch.path().join("agent-mode"), mode)?;
        Ok(())
    }

    /// (model, resumed session, rest) for each recorded provider call.
    fn calls(&self, provider: &str) -> Result<Vec<(String, String, String)>> {
        let path = self.scratch.path().join(format!("{provider}-calls"));
        Ok(fs::read_to_string(path)
            .unwrap_or_default()
            .lines()
            .map(|line| {
                let mut parts = line.splitn(3, '|').map(String::from);
                let mut next = || parts.next().unwrap_or_default();
                (next(), next(), next())
            })
            .collect())
    }

    fn usage(&self) -> Result<Vec<(String, [i64; 5])>> {
        let db = self.db()?;
        let mut stmt = db.connection().prepare(
            "SELECT role,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens,cost_microusd
             FROM model_calls WHERE state='succeeded' ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    [r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?],
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }
}

#[test]
fn claude_and_opencode_dependency_callbacks_ask_and_the_reply_runs_the_task() -> Result {
    for (provider, script) in [("claude", CLAUDE), ("opencode", OPENCODE)] {
        let f = Fixture::new()?;
        f.agent(provider, script, "dependency")?;
        f.add("Provider dependency question")?;
        f.ok(&["run"])?;
        f.question(1)?;
        support::write_executable(
            &f.scratch.path().join("bin/missing-runtime-tool"),
            b"#!/bin/sh\necho 'runtime-tool 1.2.3'\n",
        )?;
        f.reply(1, "The tool is installed")?;
        let done = f.wait_task_state("done")?;
        assert_eq!(
            done["attempts"].as_array().unwrap().len(),
            2,
            "{provider}: {done}"
        );
    }
    Ok(())
}

impl Fixture {
    /// Every judge's attempt to overwrite the project was refused by the sandbox.
    fn judges_wrote_nothing(&self, judges: usize) -> Result {
        let statuses = fs::read_to_string(self.scratch.path().join("judge-writes"))?;
        assert_eq!(statuses.lines().count(), judges, "{statuses}");
        assert!(statuses.lines().all(|status| status != "0"), "{statuses}");
        assert_eq!(
            fs::read_to_string(self.root.join("result.txt"))?,
            "verified\n"
        );
        Ok(())
    }
}

fn read_only(args: &str) -> bool {
    args.contains("--permission-mode dontAsk")
        && args.contains("--tools Read,Grep,Glob,Bash")
        && !args.contains("bypassPermissions")
}

#[test]
fn claude_runs_every_role_with_read_only_judges_session_reuse_and_uncached_usage() -> Result {
    let f = Fixture::new()?;
    f.agent("claude", CLAUDE, "review-once")?;
    f.add("Claude task")?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["lifecycle"], "succeeded", "{task}");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    let calls = f.calls("claude")?;
    let roles: Vec<_> = calls.iter().map(|(model, ..)| model.as_str()).collect();
    assert_eq!(
        roles,
        [
            "execution",
            "review",
            "validation",
            "execution",
            "review",
            "validation"
        ]
    );
    for (model, _, args) in &calls {
        assert!(args.contains("--output-format stream-json") && args.contains("--json-schema"));
        assert!(args.contains(&format!("--model {model}")));
    }
    // Reviewers and the final judge are read-only; workers never ask for permission.
    let [execution, review, judge, repair, review_again, validation] = &calls[..] else {
        unreachable!()
    };
    for (_, _, args) in [review, judge, review_again, validation] {
        assert!(read_only(args), "{args}");
    }
    for (_, _, args) in [execution, repair] {
        assert!(
            args.contains("--permission-mode bypassPermissions"),
            "{args}"
        );
    }
    f.judges_wrote_nothing(2)?;
    // The second review resumes the first review's session, and the repair resumes the
    // implementation session instead of starting cold.
    assert_eq!(review.1, "");
    assert!(review_again.1.starts_with("claude-review-"), "{calls:?}");
    assert_eq!(execution.1, "");
    assert!(repair.1.starts_with("claude-execution-"), "{calls:?}");
    let usage = f.usage()?;
    assert_eq!(usage.len(), 6);
    for (role, counts) in usage {
        assert_eq!(counts, [100, 40, 7, 10, 12_300], "{role}");
    }
    assert_eq!(
        f.db()?.connection().query_row(
            "SELECT count(*) FROM ai_sessions WHERE provider='claude' AND provider_session_id LIKE 'claude-%'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3,
        "execution (resumed by the repair), review and final judge sessions"
    );
    f.no_scratch()?;

    // The remediator is the one role besides the worker that may change the worktree.
    let f = Fixture::new()?;
    f.agent("claude", CLAUDE, "normal")?;
    f.fail_checks(11)?;
    f.add("Claude remediator")?;
    f.ok(&["run"])?;
    assert_eq!(f.ok(&["show", "1"])?["lifecycle"], "succeeded");
    let calls = f.calls("claude")?;
    let roles: Vec<_> = calls.iter().map(|(model, ..)| model.as_str()).collect();
    assert_eq!(
        roles,
        [
            vec!["execution"; 11],
            vec!["remediation", "execution", "review", "validation"]
        ]
        .concat()
    );
    let remediator = &calls[11].2;
    assert!(
        remediator.contains("--permission-mode bypassPermissions") && !read_only(remediator),
        "{remediator}"
    );
    f.no_scratch()?;
    Ok(())
}

#[test]
fn claude_asks_from_one_session_and_pause_and_resume_keep_it() -> Result {
    let f = Fixture::new()?;
    f.agent("claude", CLAUDE, "question")?;
    f.add("Ask then resume")?;
    f.ok(&["run"])?;
    assert_eq!(f.question(1)?, "Which content?");
    assert_eq!(f.ok(&["show", "1"])?["attempts_used"], 0);
    f.reply(1, "Human answer: verified")?;
    f.wait_task_state("done")?;
    let calls = f.calls("claude")?;
    // Asked, nudged once in the same session; the revised task starts a fresh one.
    let session = &calls[1].1;
    assert!(session.starts_with("claude-execution-"), "{calls:?}");
    assert_eq!(calls[2].0, "remediation");
    assert_eq!(calls[3].0, "execution");
    assert_ne!(&calls[3].1, session, "{calls:?}");

    let f = Fixture::new()?;
    // The Implement turn never answers: it lasts until Pause stops it.
    f.agent("claude", CLAUDE, "held")?;
    f.add("Pause me")?;
    let mut run = Running(f.process().arg("run").stdout(Stdio::null()).spawn()?);
    // A resume has a session to reuse only once the supervisor has recorded it.
    support::eventually("the execution session is recorded", || {
        let recorded: i64 = f.db()?.connection().query_row(
            "SELECT count(*) FROM ai_sessions WHERE role='execution' AND provider_session_id LIKE 'claude-execution-%'",
            [],
            |r| r.get(0),
        )?;
        Ok((recorded == 1).then_some(()))
    })?;
    f.ok(&["pause"])?;
    run.0.wait()?;
    f.state("paused")?;
    f.mode("normal")?;
    f.ok(&["resume"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["lifecycle"], "succeeded");
    assert_eq!(task["attempts"].as_array().unwrap().len(), 1);
    let calls = f.calls("claude")?;
    assert!(
        calls[1].1.starts_with("claude-execution-"),
        "resume reuses the paused execution session: {calls:?}"
    );
    f.no_scratch()?;
    Ok(())
}

#[test]
fn claude_limits_wait_for_the_reset_and_failures_spend_no_budget() -> Result {
    let f = Fixture::new()?;
    f.agent("claude", CLAUDE, "rate")?;
    f.add("Limited")?;
    let run = f.limit_wait()?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "waiting");
    assert_eq!(task["attempts_used"], 0);
    assert_eq!(task["attempts"][0]["wait_reason"], "rate_limit");
    assert_eq!(
        task["attempts"][0]["resume_at_ms"],
        4_102_444_800_000_i64 + 60_000
    );
    assert!(task["explanation"].as_str().is_some_and(|message| {
        message.starts_with("Claude Code limit · Until ")
            && message.ends_with("continues automatically")
    }));
    f.pause_runner(run)?;

    let f = Fixture::new()?;
    f.agent("claude", CLAUDE, "fail")?;
    f.add("Broken provider")?;
    assert_eq!(f.run_past_backoffs()?.0, Some(4));
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "failed");
    assert_eq!(task["attempts_used"], 0);
    assert!(
        task["attempts"][0]["outcome"]
            .as_str()
            .unwrap()
            .contains("Claude Code exited 1"),
        "{task}"
    );
    // Two in-turn retries per attempt; three failed attempts in a row stop the task.
    assert_eq!(task["attempts"].as_array().unwrap().len(), 3);
    let calls = f.calls("claude")?;
    assert_eq!(calls.len(), 12);
    assert!(calls[9..].iter().all(|(role, ..)| role == "remediation"));
    assert!(
        task["attempts"][2]["report"]
            .as_str()
            .unwrap()
            .contains("Supervisor diagnosis unavailable")
    );

    f.no_scratch()?;
    Ok(())
}

#[test]
fn opencode_runs_every_role_read_only_where_required_and_sums_step_usage() -> Result {
    let f = Fixture::new()?;
    f.agent("opencode", OPENCODE, "normal")?;
    f.add("OpenCode task")?;
    f.ok(&["run"])?;
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["lifecycle"], "succeeded", "{task}");
    let calls = f.calls("opencode")?;
    let roles: Vec<_> = calls.iter().map(|(model, ..)| model.as_str()).collect();
    assert_eq!(roles, ["execution", "review", "validation"]);
    f.judges_wrote_nothing(2)?;
    let (_, _, execution) = &calls[0];
    assert!(execution.starts_with("auto=yes|none"), "{execution}");
    for (_, _, reader) in &calls[1..] {
        let policy: Value = serde_json::from_str(reader.strip_prefix("auto=no|").unwrap())?;
        assert_eq!(policy["edit"], "deny");
        assert_eq!(policy["bash"]["*"], "deny");
    }
    // Workers report two steps, reviewers one; input stays uncached and cache counts disjoint.
    let usage = f.usage()?;
    assert_eq!(usage[0].1, [20, 200, 40, 12, 20_000]);
    for (_, counts) in &usage[1..] {
        assert_eq!(*counts, [10, 100, 20, 6, 10_000]);
    }
    assert_eq!(
        f.db()?.connection().query_row(
            "SELECT count(*) FROM ai_sessions WHERE provider='opencode' AND provider_session_id LIKE 'ses_%'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );

    let f = Fixture::new()?;
    f.agent("opencode", OPENCODE, "rate")?;
    f.add("Limited")?;
    // The wait ends 600 s and a minute after the moment the limit was read, which lies
    // between these two readings of the same clock however long the run took to get there.
    let before = support_now();
    let run = f.limit_wait()?;
    let after = support_now();
    let task = f.ok(&["show", "1"])?;
    assert_eq!(task["status"], "waiting");
    let resume = task["attempts"][0]["resume_at_ms"].as_i64().unwrap();
    assert!(
        (before + 660_000..=after + 660_000).contains(&resume),
        "retry-after 600s plus a minute: {resume} is not {before}..={after} + 660000"
    );
    f.pause_runner(run)?;
    f.no_scratch()?;
    Ok(())
}

fn support_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

#[test]
fn real_tui_runs_a_claude_task_by_keyboard_and_mouse() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        f.agent("claude", CLAUDE, "normal")?;
        f.add("Claude in the TUI")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 120, 36)?;
        t.screen("claude current", |s| {
            s.contains("Claude in the TUI") && s.contains("╭ Workflow")
        })?;
        if mouse {
            t.click_action("u Readiness")?;
        } else {
            t.send("u")?;
        }
        let ready = t.screen("claude readiness", |s| {
            s.contains("OK · Claude Code CLI") && s.contains("Can run")
        })?;
        crate::support::record("CLAUDE READINESS", mouse, &ready);
        if mouse {
            click_readiness_forward(&mut t)?;
        } else {
            t.send("r")?;
        }
        let done = after_supervisor(&f, &t, "claude complete", |s| {
            support::finished(s) && s.contains("Queue complete.")
        })?;
        crate::support::record("CLAUDE COMPLETE", mouse, &done);
        let task = f.ok(&["show", "1"])?;
        assert_eq!(task["lifecycle"], "succeeded");
        assert_eq!(
            f.calls("claude")?
                .iter()
                .map(|(model, ..)| model.as_str())
                .collect::<Vec<_>>(),
            ["execution", "review", "validation"],
            "{task:#}\n{}",
            f.ok(&["events", "--after", "0"])
                .map_or_else(|e| e.to_string(), |l| l.to_string())
        );
        t.send("q")?;
        t.finish()?;
        f.no_scratch()?;
    }
    Ok(())
}

#[test]
fn offline_claude_is_blocked_and_explained_in_readiness_and_configuration() -> Result {
    for mouse in [false, true] {
        let f = Fixture::new()?;
        f.agent("claude", CLAUDE, "normal")?;
        f.ok(&["init", "--agent-network", "off"])?;
        f.add("Offline Claude")?;
        let mut t = Terminal::open_project(BIN, f.scratch.path(), &f.root, 140, 40)?;
        t.screen("offline current", |s| s.contains("Offline Claude"))?;
        if mouse {
            t.click_action("u Readiness")?;
        } else {
            t.send("u")?;
        }
        let readiness = t.screen("offline writable readiness", |s| {
            s.contains("BLOCK · Writable workers")
                && s.contains("Claude Code cannot enforce Agent network Off")
                && s.contains("9 Config, e Preferences")
        })?;
        crate::support::record("OFFLINE READINESS", mouse, &readiness);
        t.send("\x1b")?;
        t.screen("readiness closed", |s| !s.contains("Execution readiness"))?;
        if mouse {
            t.click("9 Config")?;
            t.screen("configuration view", |s| s.contains("Storage: task output"))?;
            t.click_action("e Preferences")?;
        } else {
            t.send("9")?;
            t.send("e")?;
        }
        let config = t.screen("offline network configuration", |s| {
            s.contains("Agent network") && s.contains("cannot enforce Off")
        })?;
        crate::support::record("OFFLINE CONFIGURATION", mouse, &config);
        t.send("\x03")?;
        t.finish()?;
        f.ok(&["run"])?;
        f.question(1)?;
        let message = f.question_topic(1)?["messages"][0].to_string();
        assert!(
            message.contains("cannot enforce Agent network Off"),
            "{message}"
        );
        let calls = f.calls("claude")?;
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].0, "remediation");
        assert!(read_only(&calls[0].2));
        assert!(!f.root.join("result.txt").exists());
        f.no_scratch()?;
    }
    Ok(())
}
