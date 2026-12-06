use super::*;

fn propose(f: &Fixture, kind: &str, source: &str, guidance: &str) -> Result<String> {
    let proposal = f.ok(&[
        "knowledge",
        "propose",
        "--kind",
        "fix",
        "--topic",
        "atomic-writes",
        "--title",
        "Atomic writes",
        "--applicability",
        "Checkpoint files on local disks",
        "--guidance",
        guidance,
        "--reusable-because",
        "Every checkpoint writer needs interruption recovery",
        "--source-kind",
        kind,
        "--source",
        source,
    ])?;
    Ok(proposal["id"].as_str().unwrap().to_owned())
}

fn approve(f: &Fixture, id: &str) -> Result<Value> {
    f.ok(&[
        "knowledge",
        "approve",
        id,
        "--reason",
        "Source supports repeated checkpoint recovery",
    ])
}

fn missing(f: &Fixture, root: &Path, id: &str) -> Result {
    let result = f
        .process_in(root)
        .args(["--json", "knowledge", "get", id, "--all"])
        .output()?;
    assert_eq!(result.status.code(), Some(3), "{result:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&result.stderr)?["error"]["code"],
        "not_found"
    );
    Ok(())
}

pub(super) fn save(f: &Fixture, root: &Path, id: &str, options: &[&str]) -> Result<Value> {
    let mut args = vec![
        "knowledge",
        "save",
        id,
        "--reason",
        "The evidence supports the selected scope",
    ];
    args.extend_from_slice(options);
    let preview = f.ok_in(root, &args)?;
    args.extend(["--apply", preview["token"].as_str().unwrap()]);
    f.ok_in(root, &args)
}

#[test]
fn cli_knowledge_get_keeps_json_when_recording_a_source_change_fails() -> Result {
    let f = Fixture::new()?;
    let id = propose(&f, "file", "README.md", "Use atomic rename")?;
    approve(&f, &id)?;
    fs::write(f.root.join("README.md"), "Verification source changed\n")?;
    let db = f.db()?;
    // Fail after the withheld flag and earlier deadline are written in the transaction.
    db.connection().execute_batch(
        "CREATE TRIGGER refuse_test_generation BEFORE UPDATE OF generation ON knowledge_catalogs
         BEGIN SELECT RAISE(ABORT,'fixture refuses source change'); END;",
    )?;

    let all = f
        .process()
        .args(["--json", "knowledge", "get", &id, "--all"])
        .output()?;
    assert!(all.status.success(), "{all:?}");
    let detail: Value = serde_json::from_slice(&all.stdout)?;
    assert_eq!(detail["data"]["verification"], "changed");
    assert!(String::from_utf8(all.stderr)?.contains("fixture refuses source change"));

    let default = f
        .process()
        .args(["--json", "knowledge", "get", &id])
        .output()?;
    assert_eq!(default.status.code(), Some(3), "{default:?}");
    assert!(default.stdout.is_empty());
    let error: Value = serde_json::from_slice(&default.stderr)?;
    assert_eq!(error["error"]["code"], "not_found");
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("fixture refuses source change")
    );
    Ok(())
}

#[test]
fn owner_preview_binds_exact_wording_and_scope_and_withdrawal_keeps_local_advice() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("another")?;
    f.add("Agree on checkpoint recovery")?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Recovery",
        "Use atomic rename. Private customer note.",
        "--kind",
        "decision",
    ])?;
    let id = propose(&f, "discussion", "1/1", "Rename checkpoints into place")?;
    let default = f.ok(&["knowledge", "save", &id, "--reason", "Use in this project"])?;
    assert_eq!(default["scope_label"], "This project");
    assert_eq!(
        default["scope_choices"],
        serde_json::json!(["This project", "All my projects on this instance"])
    );
    missing(&f, &other, &id)?;
    let args = [
        "knowledge",
        "save",
        &id,
        "--scope",
        "instance",
        "--guidance",
        "Rename completed checkpoints atomically",
        "--reason",
        "Portable rule selected by the owner",
    ];
    let preview = f.ok(&args)?;
    assert_eq!(preview["scope_label"], "All my projects on this instance");
    assert_eq!(
        preview["advice"]["guidance"],
        "Rename completed checkpoints atomically"
    );
    assert!(!preview.to_string().contains("Private customer note"));
    missing(&f, &other, &id)?;
    let token = preview["token"].as_str().unwrap();
    let unauthorized = f
        .process()
        .args(["--json", "--actor-kind", "ai"])
        .args(args)
        .args(["--apply", token])
        .output()?;
    assert!(!unauthorized.status.success(), "{unauthorized:?}");

    // A matching token cannot authorize different wording, even after a process restart.
    let wrong = f
        .process()
        .arg("--json")
        .args([
            "knowledge",
            "save",
            &id,
            "--scope",
            "instance",
            "--guidance",
            "Different wording",
            "--reason",
            "Portable rule selected by the owner",
            "--apply",
            token,
        ])
        .output()?;
    assert_eq!(wrong.status.code(), Some(4), "{wrong:?}");
    missing(&f, &other, &id)?;
    f.ok(&["shutdown"])?;
    let mut apply = args.to_vec();
    apply.extend(["--apply", token]);
    let local = f.ok(&apply)?;
    assert_eq!(local["sources"][0]["locator"], "1/1");
    let remote = f.ok_in(&other, &["knowledge", "get", &id, "--all"])?;
    assert_eq!(remote["scope"], "instance");
    assert_eq!(remote["advice"], preview["advice"]);
    assert_eq!(remote["provenance"], local["provenance"]);
    assert_eq!(remote["sources"], serde_json::json!([]));
    assert!(remote.get("history").is_none());
    assert_eq!(
        f.ok_in(&other, &["knowledge", "search", "atomic"])?["entries"][0]["scope"],
        "instance"
    );
    assert_eq!(
        f.process()
            .arg("--json")
            .args(apply)
            .output()?
            .status
            .code(),
        Some(4)
    );

    let withdrawn = save(&f, &f.root, &id, &[])?;
    assert_eq!(withdrawn["status"], "active");
    assert_eq!(withdrawn["scope"], "project");
    assert_eq!(withdrawn["publication"]["status"], "withdrawn");
    missing(&f, &other, &id)?;
    assert_eq!(
        f.ok_in(&other, &["knowledge", "search", "atomic"])?["entries"],
        serde_json::json!([])
    );
    assert_eq!(
        f.ok(&["knowledge", "get", &id])?["advice"],
        preview["advice"]
    );
    Ok(())
}

#[test]
fn shared_admission_flags_cross_project_conflicts_without_retiring_local_claims() -> Result {
    let f = Fixture::new()?;
    let another = f.second_project("another")?;
    let third = f.second_project("third")?;
    let first = propose(
        &f,
        "file",
        "README.md",
        "Rename completed checkpoints into place",
    )?;
    let second = f.ok_in(
        &another,
        &[
            "knowledge",
            "propose",
            "--kind",
            "fix",
            "--topic",
            "atomic-writes",
            "--title",
            "Atomic writes",
            "--applicability",
            "Checkpoint files on local disks",
            "--guidance",
            "Update checkpoints in place",
            "--reusable-because",
            "Audit the checkpoint writer",
            "--source-kind",
            "file",
            "--source",
            "README.md",
        ],
    )?;
    let second = second["id"].as_str().unwrap();
    let shared = [
        "--scope",
        "instance",
        "--role",
        "review",
        "--category",
        "code",
    ];
    save(&f, &f.root, &first, &shared)?;
    assert_eq!(
        f.ok_in(&third, &["knowledge", "get", &first])?["scope"],
        "instance"
    );
    let conflict = save(&f, &another, second, &shared)?;
    assert_eq!(conflict["publication"]["status"], "conflicted");
    missing(&f, &third, &first)?;
    missing(&f, &third, second)?;
    assert_eq!(f.ok(&["knowledge", "get", &first])?["scope"], "project");
    assert_eq!(
        f.ok_in(&another, &["knowledge", "get", second])?["status"],
        "active"
    );

    save(&f, &another, second, &[])?;
    missing(&f, &third, &first)?;
    let mut excepted = shared.to_vec();
    excepted.extend(["--except-project", "third"]);
    save(&f, &f.root, &first, &excepted)?;
    missing(&f, &third, &first)?;
    assert_eq!(
        f.ok_in(&third, &["knowledge", "search", "atomic"])?["entries"],
        serde_json::json!([])
    );
    Ok(())
}

#[test]
fn selected_transfer_preserves_provenance_across_projects_and_instances() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("another")?;
    let id = propose(
        &f,
        "file",
        "README.md",
        "Write then atomically rename the checkpoint",
    )?;
    assert_eq!(approve(&f, &id)?["status"], "active");
    let commit = f.git(&["rev-parse", "HEAD"])?;
    let duplicate = propose(
        &f,
        "commit",
        commit.trim(),
        "Write then atomically rename the checkpoint",
    )?;
    assert_eq!(
        f.ok(&["knowledge", "get", &duplicate, "--all"])?["status"],
        "archived"
    );
    let selected = f.ok(&["knowledge", "get", &id])?;
    assert_eq!(selected["sources"].as_array().unwrap().len(), 2);
    assert_eq!(selected["provenance"]["author"], "owner");
    assert_eq!(selected["verification"], "verified");

    missing(&f, &other, &id)?;
    assert_eq!(
        f.ok_in(&other, &["knowledge", "search", "atomic"])?["entries"],
        serde_json::json!([])
    );
    let transfer = f.scratch.path().join("selected.json");
    let path = transfer.to_str().unwrap();
    f.ok(&["knowledge", "export", path, &id])?;
    let exported = fs::read_to_string(&transfer)?;
    assert!(exported.starts_with("{\n"));
    let saved: Value = serde_json::from_str(&exported)?;
    assert_eq!(saved["schema_version"], 1);
    assert_eq!(saved["entries"].as_array().unwrap().len(), 1);
    assert_eq!(saved["entries"][0]["id"], id);

    assert_other_project_import(&f, &other, path, &id, &selected["provenance"])?;

    let fresh = Fixture::new()?;
    let roundtrip = fresh.ok(&["knowledge", "import", path, "--apply"])?;
    assert_eq!(roundtrip["entries"][0]["entry"]["status"], "proposed");
    assert_eq!(roundtrip["entries"][0]["entry"]["verification"], "verified");
    assert_eq!(
        roundtrip["entries"][0]["entry"]["provenance"],
        selected["provenance"]
    );
    assert_eq!(approve(&fresh, &id)?["status"], "active");
    assert_eq!(
        fresh.ok(&["knowledge", "import", path, "--apply"])?["entries"][0]["action"],
        "identical"
    );

    preserve_divergent_edits(&fresh, saved, &id)
}

#[test]
fn reimport_adds_unverified_sources_to_the_existing_entry_once() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("another")?;
    let guidance = "Write then atomically rename the checkpoint";
    let id = propose(&f, "file", "README.md", guidance)?;
    approve(&f, &id)?;
    let transfer = f.scratch.path().join("sources.json");
    let path = transfer.to_str().unwrap();
    f.ok(&["knowledge", "export", path, &id])?;
    f.ok_in(&other, &["knowledge", "import", path, "--apply"])?;
    f.add("Discuss repeated checkpoint recovery")?;
    let discussion = f.ok(&["discussion", "1", "topic", "Checkpoint evidence", guidance])?;
    let source = format!("1/{}", discussion["posted"]["message"]);
    propose(&f, "discussion", &source, guidance)?;
    let transfer = f.scratch.path().join("updated-sources.json");
    let path = transfer.to_str().unwrap();
    f.ok(&["knowledge", "export", path, &id])?;

    let before = f.ok_in(&other, &["knowledge", "get", &id, "--all"])?;
    let preview = f.ok_in(&other, &["knowledge", "import", path])?;
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["entries"][0]["action"], "updated");
    assert_eq!(
        f.ok_in(&other, &["knowledge", "get", &id, "--all"])?,
        before
    );

    let applied = f.ok_in(&other, &["knowledge", "import", path, "--apply"])?;
    assert_eq!(applied["conflicts"], serde_json::json!([]));
    assert_eq!(applied["entries"][0]["action"], "updated");
    assert_eq!(applied["entries"][0]["destination_id"], id);
    let updated = &applied["entries"][0]["entry"];
    assert_eq!(updated["status"], "proposed");
    assert_eq!(updated["sources"].as_array().unwrap().len(), 2);
    let added = updated["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["locator"] == source)
        .unwrap();
    assert_eq!(added["verification"], "needs_verification");
    assert_eq!(added["supports_guidance"], false);
    assert_eq!(updated["history"][1]["action"], "sources_imported");
    let retry = f.ok_in(&other, &["knowledge", "import", path, "--apply"])?;
    assert_eq!(retry["entries"][0]["action"], "identical");
    assert_eq!(retry["entries"][0]["entry"], *updated);
    let cards = f.ok_in(&other, &["knowledge", "search", "atomic", "--all"])?;
    assert_eq!(cards["entries"].as_array().unwrap().len(), 1);
    Ok(())
}

#[test]
fn second_project_worker_reads_shared_rule_and_fresh_reviews_receive_only_applicable_guidance()
-> Result {
    let f = Fixture::new()?;
    let other = f.second_project("another")?;
    let rule = propose(
        &f,
        "file",
        "README.md",
        "Review checkpoint recovery after interruption",
    )?;
    let private = f.ok(&[
        "knowledge",
        "propose",
        "--kind",
        "decision",
        "--topic",
        "private-notes",
        "--title",
        "Private notes",
        "--applicability",
        "Origin project",
        "--guidance",
        "Private customer deployment detail",
        "--reusable-because",
        "Local operations reference",
        "--source-kind",
        "file",
        "--source",
        "README.md",
    ])?;
    let private = private["id"].as_str().unwrap();
    approve(&f, private)?;
    let shared = [
        "--scope",
        "instance",
        "--role",
        "review",
        "--category",
        "code",
    ];
    save(&f, &f.root, &rule, &shared)?;
    fs::write(f.scratch.path().join("shared-id"), &rule)?;
    fs::write(f.scratch.path().join("private-id"), private)?;
    support::write_executable(
        &f.scratch.path().join("bin/codex"),
        r#"#!/bin/sh
set -eu
model=
while [ "$#" -gt 0 ]; do
  case "$1" in -m) shift; model=$1;; esac
  shift
done
prompt=$(cat)
case_id=$(cat "$HOME/knowledge-case")
shared=$(cat "$HOME/shared-id")
private=$(cat "$HOME/private-id")
printf '{"type":"thread.started","thread_id":"knowledge-%s-%s"}\n' "$case_id" "$model"
if [ "$model" = execution ]; then
  if printf '%s\n' "$prompt" | grep -qF "$shared"; then exit 9; fi
  call=$(printf '%s\n' "$prompt" | grep -m1 -oE "'[^']+' --json --worker-token '[^']+' knowledge search QUERY")
  bin=$(printf '%s' "$call" | cut -d "'" -f 2)
  token=$(printf '%s' "$call" | cut -d "'" -f 4)
  "$bin" --json --worker-token "$token" knowledge search atomic > "$TMPDIR/search.json"
  if [ "$case_id" = withdrawn ] || [ "$case_id" = excepted ]; then
    if grep -qF "$shared" "$TMPDIR/search.json"; then exit 9; fi
    rc=0
    "$bin" --json --worker-token "$token" knowledge get "$shared" || rc=$?
    test "$rc" = 3
  else
    grep -qF "$shared" "$TMPDIR/search.json"
    "$bin" --json --worker-token "$token" knowledge get "$shared" > "$TMPDIR/get.json"
    grep -q '"scope":"instance"' "$TMPDIR/get.json"
    grep -q '"sources":\[\]' "$TMPDIR/get.json"
    if [ "$case_id" = edited ]; then
      grep -qF 'Review staged checkpoint recovery and verify the prior file' "$TMPDIR/get.json"
      if grep -qF 'Review checkpoint recovery after interruption' "$TMPDIR/get.json"; then exit 9; fi
    else
      grep -qF 'Review checkpoint recovery after interruption' "$TMPDIR/get.json"
    fi
  fi
  rc=0
  "$bin" --json --worker-token "$token" knowledge get "$private" || rc=$?
  test "$rc" = 3
  "$bin" --json --worker-token "$token" knowledge search private > "$TMPDIR/private.json"
  if grep -qF "$private" "$TMPDIR/private.json"; then exit 9; fi
  if [ "$case_id" = initial ]; then
    propose() {
      "$bin" --json --worker-token "$token" knowledge propose --kind decision \
        --topic scratch-work --title "Private worker proposal" --applicability "This project" \
        --guidance "Keep scratch separate" --reusable-because "Every task uses scratch" \
        --source-kind discussion --source "$1"
    }
    task=$(cat "$HOME/discussion-task")
    message=$(cat "$HOME/discussion-message")
    first=$(propose "$task/$message")
    test "$first" = "$(propose "$task/$message")"
    printf '%s\n' "$first" > "$HOME/worker-proposal"
    if propose "1/$message"; then exit 9; fi
    if "$bin" --json --worker-token "$token" knowledge save "$shared" --scope instance --reason test; then exit 9; fi
  fi
  printf 'verified\n' > result.txt
  printf '%s\n' "$case_id" > work-marker.txt
elif [ "$model" = review ]; then
  printf '%s\n' "$prompt" > "$HOME/review-prompt-$case_id"
fi
printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"{\"outcome\":\"complete\",\"summary\":\"Verified result\",\"question\":null,\"direction\":{\"call\":\"improving\",\"evidence\":\"The work is closer to done.\",\"plan\":null,\"question\":null},\"criteria\":[{\"ordinal\":1,\"passed\":true,\"evidence\":\"Verified result.txt\"}],\"findings\":[]}"}}'
printf '%s\n' '{"type":"turn.completed","usage":{}}'
"#,
    )?;

    f.add("Reserve a task in the source project")?;
    for (scenario, category, wanted) in [
        (
            "initial",
            "code",
            Some("Review checkpoint recovery after interruption"),
        ),
        ("writing", "documents", None),
        ("excepted", "code", None),
        (
            "edited",
            "code",
            Some("Review staged checkpoint recovery and verify the prior file"),
        ),
        ("withdrawn", "code", None),
    ] {
        fs::write(f.scratch.path().join("knowledge-case"), scenario)?;
        if scenario == "edited" {
            let mut options = shared.to_vec();
            options.extend(["--guidance", wanted.unwrap(), "--clear-exceptions"]);
            save(&f, &f.root, &rule, &options)?;
        } else if scenario == "excepted" {
            let mut options = shared.to_vec();
            options.extend(["--except-project", "another"]);
            save(&f, &f.root, &rule, &options)?;
        } else if scenario == "withdrawn" {
            save(&f, &f.root, &rule, &[])?;
        }
        let task = f.ok_in(
            &other,
            &[
                "add",
                "--title",
                "Prepare a release",
                "--goal",
                "Record a verified release marker",
                "--criterion",
                "result.txt contains verified",
                "--category",
                category,
            ],
        )?["tasks"][0]["id"]
            .to_string();
        if scenario == "initial" {
            let post = f.ok_in(
                &other,
                &[
                    "discussion",
                    &task,
                    "topic",
                    "Scratch",
                    "Keep scratch separate",
                    "--kind",
                    "decision",
                ],
            )?;
            fs::write(f.scratch.path().join("discussion-task"), &task)?;
            fs::write(
                f.scratch.path().join("discussion-message"),
                post["posted"]["message"].to_string(),
            )?;
        }
        let outcome = f.process_in(&other).args(["--json", "run"]).output()?;
        assert!(outcome.status.success(), "scenario {scenario}: {outcome:?}");
        let prompt =
            fs::read_to_string(f.scratch.path().join(format!("review-prompt-{scenario}")))?;
        let present = prompt.contains(&rule);
        assert_eq!(present, wanted.is_some(), "{scenario}: {prompt}");
        if let Some(wording) = wanted {
            assert!(prompt.contains(wording));
            let count: i64 = f.db()?.connection().query_row(
                "SELECT count(*) FROM attempt_output o JOIN attempts a ON a.id=o.attempt_id
                 WHERE a.task_id=?1 AND o.content=?2",
                rusqlite::params![task, format!("Shared knowledge used (review): {rule}")],
                |r| r.get(0),
            )?;
            assert_eq!(count, 1);
        }
        assert!(!prompt.contains(private));
    }
    let response: Value =
        serde_json::from_slice(&fs::read(f.scratch.path().join("worker-proposal"))?)?;
    let proposal = response["data"]["id"].as_str().unwrap();
    assert_eq!(
        f.ok_in(&other, &["knowledge", "get", proposal, "--all"])?["status"],
        "proposed"
    );
    missing(&f, &f.root, proposal)?;
    Ok(())
}

fn assert_other_project_import(
    f: &Fixture,
    other: &Path,
    path: &str,
    id: &str,
    provenance: &Value,
) -> Result {
    let preview = f.ok_in(
        other,
        &["--project-name", "another", "knowledge", "import", path],
    )?;
    assert_eq!(preview["destination"], "another");
    assert_eq!(preview["applied"], false);
    assert_eq!(preview["entries"][0]["entry"]["verification"], "changed");
    assert!(
        preview["entries"][0]["entry"]["sources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["verification"] == "needs_verification")
    );
    missing(f, other, id)?;
    let received = f.ok_in(other, &["knowledge", "import", path, "--apply"])?;
    assert_eq!(received["applied"], true);
    assert_eq!(received["entries"][0]["entry"]["status"], "proposed");
    assert_eq!(
        received["entries"][0]["entry"]["sources"][0]["supports_guidance"],
        false
    );
    assert_eq!(received["entries"][0]["entry"]["provenance"], *provenance);
    assert_eq!(
        f.ok_in(other, &["knowledge", "import", path, "--apply"])?["entries"][0]["action"],
        "identical"
    );
    assert_eq!(
        f.ok_in(other, &["knowledge", "get", id, "--all"])?["history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    Ok(())
}

fn preserve_divergent_edits(fresh: &Fixture, mut saved: Value, id: &str) -> Result {
    saved["entries"][0]["advice"]["guidance"] = "Write the checkpoint in place".into();
    let changed = fresh.scratch.path().join("divergent.json");
    fs::write(&changed, serde_json::to_vec_pretty(&saved)?)?;
    let changed = changed.to_str().unwrap();
    let preview = fresh.ok(&["knowledge", "import", changed])?;
    assert_eq!(preview["entries"][0]["action"], "conflicting_edit");
    let refused = fresh
        .process()
        .args(["--json", "knowledge", "import", changed, "--apply"])
        .output()?;
    assert_eq!(refused.status.code(), Some(4));
    assert_eq!(fresh.ok(&["knowledge", "get", id])?["status"], "active");
    let applied = fresh.ok(&["knowledge", "import", changed, "--apply", "--keep-both"])?;
    assert_eq!(applied["entries"][0]["entry"]["status"], "conflicted");
    assert_eq!(applied["entries"][0]["entry"]["conflicts"][0]["id"], id);
    assert_eq!(
        fresh.ok(&["knowledge", "search", "writes"])?["entries"],
        serde_json::json!([])
    );
    let repeated = fresh.ok(&["knowledge", "import", changed, "--apply"])?;
    assert_eq!(repeated["entries"][0]["action"], "identical");
    assert_eq!(
        repeated["entries"][0]["destination_id"],
        applied["entries"][0]["destination_id"]
    );

    fresh.ok(&["project-delete", "1", "--confirm", "project"])?;
    let db = fresh.db()?;
    for table in [
        "knowledge_entries",
        "knowledge_sources",
        "knowledge_conflicts",
        "knowledge_history",
        "knowledge_imports",
        "knowledge_catalogs",
    ] {
        let n: i64 =
            db.connection()
                .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                    row.get(0)
                })?;
        assert_eq!(n, 0, "project removal left {table}");
    }
    Ok(())
}

#[test]
fn worker_uses_the_real_cli_through_its_project_capability() -> Result {
    let f = Fixture::new()?;
    f.second_project("another")?;
    let id = propose(
        &f,
        "file",
        "README.md",
        "Write then atomically rename the checkpoint",
    )?;
    approve(&f, &id)?;
    // The provider fixture invokes the real installed-role CLI from an execution
    // sandbox. The live guardian resolves the worker token to its own project.
    fs::write(f.scratch.path().join("expected-entry"), &id)?;
    support::write_executable(
        &f.scratch.path().join("bin/codex"),
        r#"#!/bin/sh
set -eu
model=
while [ "$#" -gt 0 ]; do
  case "$1" in -m) shift; model=$1;; esac
  shift
done
prompt=$(cat)
printf '%s\n' '{"type":"thread.started","thread_id":"knowledge-test"}'
if [ "$model" = execution ]; then
  call=$(printf '%s\n' "$prompt" | grep -m1 -oE "'[^']+' --json --worker-token '[^']+' knowledge search QUERY") || { echo 'Lookup command absent from prompt' >&2; exit 9; }
  bin=$(printf '%s' "$call" | cut -d "'" -f 2)
  token=$(printf '%s' "$call" | cut -d "'" -f 4)
  expected=$(cat "$HOME/expected-entry")
  "$bin" --json --worker-token "$token" knowledge search atomic --limit 1 > "$TMPDIR/search.json"
  grep -qF "$expected" "$TMPDIR/search.json" || { cat "$TMPDIR/search.json" >&2; exit 9; }
  "$bin" --json --worker-token "$token" knowledge get "$expected" > "$TMPDIR/get.json"
  grep -qF 'Write then atomically rename' "$TMPDIR/get.json" || { cat "$TMPDIR/get.json" >&2; exit 9; }
  if "$bin" --json --project "$HOME/another" --worker-token "$token" knowledge get "$expected"; then exit 9; fi
  if "$bin" --json --worker-token wrong knowledge get "$expected"; then exit 9; fi
  touch "$HOME/knowledge-looked-up"
  while :; do sleep 0.05; done
fi
"#,
    )?;
    f.add("Look up a proven checkpoint fix")?;
    let mut run = Running(f.process().args(["run"]).stdout(Stdio::null()).spawn()?);
    support::eventually("worker completes real knowledge calls", || {
        Ok(f.scratch
            .path()
            .join("knowledge-looked-up")
            .is_file()
            .then_some(()))
    })?;
    f.ok(&["pause"])?;
    support::eventually("paused lookup worker reaped", || Ok(run.0.try_wait()?))?;
    f.state("paused")?;
    Ok(())
}

#[test]
fn discussion_proposes_a_linked_entry_and_the_observer_reviews_it_after_restart() -> Result {
    let f = Fixture::new()?;
    f.add("Agree on atomic writes")?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    support::write_executable(
        &f.scratch.path().join("bin/codex"),
        r#"#!/bin/sh
set -eu
prompt=$(cat)
printf '%s\n' '{"type":"thread.started","thread_id":"knowledge-planning"}'
case "$prompt" in
 *"read-only conversation planner"*)
  printf '%s\n' '{"type":"item.completed","item":{"type":"agent_message","text":"{\"messages\":[{\"kind\":\"proposal\",\"body\":\"Reuse the atomic write decision.\",\"reply_to\":null}],\"brief\":null,\"references\":[1],\"executor_input\":null,\"knowledge\":{\"source_message\":1,\"advice\":{\"kind\":\"decision\",\"topic\":\"atomic-writes\",\"title\":\"Atomic writes\",\"applicability\":\"Local checkpoint files\",\"version_scope\":\"\",\"environment_scope\":\"\",\"guidance\":\"Rename the completed checkpoint into place.\",\"reusable_because\":\"All checkpoint writers face interruption.\"}}}"}}' ;;
 *"Review this project's reusable knowledge"*)
  id=$(cat "$HOME/planning-entry")
  printf '%s\n' "$prompt" > "$TMPDIR/knowledge-prompt"
  grep -q 'Rename the completed checkpoint into place' "$TMPDIR/knowledge-prompt"
  printf '{"type":"item.completed","item":{"type":"agent_message","text":"{\\"decisions\\":[{\\"id\\":\\"%s\\",\\"action\\":\\"activate\\",\\"related_id\\":null,\\"source_index\\":1,\\"reason\\":\\"The owner decision applies to all local checkpoints.\\"}]}"}}\n' "$id" ;;
 *) exit 9 ;;
esac
printf '%s\n' '{"type":"turn.completed","usage":{}}'
"#,
    )?;
    f.ok(&[
        "discussion",
        "1",
        "topic",
        "Checkpoint writes",
        "Rename the completed checkpoint into place",
        "--kind",
        "decision",
        "--plan",
    ])?;
    let proposed = support::eventually("planner knowledge proposal", || {
        let items = f.ok(&["knowledge", "search", "atomic", "--all"])?;
        Ok(items["entries"][0]["id"].as_str().map(str::to_owned))
    })?;
    let card = f.ok(&["knowledge", "get", &proposed, "--all"])?;
    assert_eq!(card["status"], "proposed");
    assert_eq!(card["provenance"]["author"], "planner codex/planning");
    assert_eq!(card["sources"][0]["locator"], "1/1");
    assert_eq!(card["sources"][0]["kind"], "discussion");
    assert!(
        f.ok(&["discussion", "1"])?["topics"][0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["body"].as_str().unwrap().contains(&proposed))
    );

    // Another catalog with the same numeric discussion IDs cannot resolve the source.
    let fresh = Fixture::new()?;
    fresh.add("Use the same local ID")?;
    fresh.ok(&[
        "discussion",
        "1",
        "topic",
        "Checkpoint writes",
        "Rename the completed checkpoint into place",
        "--kind",
        "decision",
    ])?;
    let transfer = f.scratch.path().join("discussion.json");
    let transfer = transfer.to_str().unwrap();
    f.ok(&["knowledge", "export", transfer, &proposed])?;
    let import = fresh.ok(&["knowledge", "import", transfer, "--apply"])?;
    assert_eq!(
        import["entries"][0]["entry"]["verification"],
        "needs_verification"
    );

    fs::write(f.scratch.path().join("planning-entry"), &proposed)?;
    f.ok(&["shutdown"])?;
    f.db()?
        .connection()
        .execute("UPDATE knowledge_catalogs SET due_at_ms=1", [])?;
    let schedule = f.ok(&["knowledge", "schedule"])?;
    assert_eq!(schedule["schedule"]["due_at_ms"], 1);
    support::eventually("observer applies scheduled knowledge review", || {
        let result = f.ok(&["knowledge", "search", "atomic"])?;
        if result["entries"][0]["id"] == proposed {
            Ok(Some(()))
        } else {
            let status = f.ok(&["knowledge", "schedule"])?;
            assert!(status["schedule"]["last_error"].is_null(), "{status}");
            Ok(None)
        }
    })?;
    let history = f.ok(&["knowledge", "get", &proposed, "--all"])?;
    assert_eq!(history["history"][1]["actor"], "planner codex/planning");
    assert!(
        history["history"][1]["reason"]
            .as_str()
            .unwrap()
            .contains("discussion 1/1")
    );
    assert!(
        f.ok(&["knowledge", "schedule"])?["schedule"]["due_at_ms"]
            .as_i64()
            .unwrap()
            > 1
    );
    Ok(())
}

#[test]
fn rejected_discussion_knowledge_keeps_the_answer_brief_and_note() -> Result {
    let f = Fixture::new()?;
    f.add("Choose checkpoint recovery")?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    support::write_executable(
        &f.scratch.path().join("bin/codex"),
        r#"#!/bin/sh
set -eu
schema=
while [ "$#" -gt 0 ]; do
    if [ "$1" = "--output-schema" ]; then
        schema=$2
        break
    fi
    shift
done
test -n "$schema"
grep -Fq '"knowledge"' "$schema"
grep -Fq '"advice"' "$schema"
if grep -Eq '"(minLength|maxLength|pattern)"[[:space:]]*:' "$schema"; then
    printf '%s\n' 'Unexpected string constraint in conversation planner schema' >&2
    exit 3
fi
prompt=$(cat)
printf '%s\n' "$prompt" | grep -Fq 'topic of 1–80 characters using only lowercase ASCII letters, digits, and hyphens'
printf '%s\n' "$prompt" | grep -Fq 'up to 80 characters using only lowercase ASCII letters, digits, periods, underscores, and hyphens'
printf '%s\n' "$prompt" | grep -Fq '1–120 characters for title, 1–240 for applicability, 1–900 for guidance, and 1–240 for reusable_because'
id=$(printf '%s\n' "$prompt" | sed -n 's/^Selected message #//p')
printf '%s\n' '{"type":"thread.started","thread_id":"knowledge-rejected"}'
sed "s/987654321/$id/g" "$HOME/planner-reply"
printf '%s\n' '{"type":"turn.completed","usage":{}}'
"#,
    )?;
    let outside = f.ok(&[
        "discussion",
        "1",
        "topic",
        "Other topic",
        "Separate evidence",
    ])?;
    let valid = serde_json::json!({
        "kind":"decision","topic":"atomic-writes","title":"Atomic writes",
        "applicability":"Local checkpoints","version_scope":"","environment_scope":"",
        "guidance":"Rename the complete file.","reusable_because":"Restarts can interrupt writes."
    });
    for (index, (field, value, reason)) in [
        ("topic", "Atomic-Writes".into(), "lowercase topic"),
        (
            "version_scope",
            "v2 beta".into(),
            "version or environment label",
        ),
        ("title", "x".repeat(121), "Title must contain"),
        ("guidance", "x".repeat(901), "Guidance must contain"),
        ("kind", "fixes".into(), "Invalid knowledge proposal fields"),
        ("", String::new(), "a message in this topic or its origin"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut advice = valid.clone();
        if !field.is_empty() {
            advice[field] = value.into();
        }
        let source = if field.is_empty() {
            outside["posted"]["message"].clone()
        } else {
            987654321.into()
        };
        let reply = serde_json::json!({
            "messages":[{"kind":"answer","body":"Rename the complete file.","reply_to":null}],
            "brief":"Use atomic rename for checkpoints.","references":[],"executor_input":null,
            "knowledge":{"source_message":source,"advice":advice}
        });
        let event = serde_json::json!({
            "type":"item.completed","item":{"type":"agent_message","text":reply.to_string()}
        });
        fs::write(f.scratch.path().join("planner-reply"), format!("{event}\n"))?;
        let title = format!("Question {}", index + 1);
        let posted = f.ok(&[
            "discussion",
            "1",
            "topic",
            &title,
            "How should checkpoints be saved?",
            "--kind",
            "question",
        ])?;
        let topic = support::eventually("answer and rejection note", || {
            let data = f.ok(&["discussion", "1"])?;
            let topic = &data["topics"][index + 1];
            let question = &topic["messages"][0];
            assert_ne!(question["planning"], "failed", "{topic}");
            Ok((question["planning"] == "ready").then(|| topic.clone()))
        })?;
        let messages = topic["messages"].as_array().unwrap();
        let question = &posted["posted"]["message"];
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0]["unanswered"], false);
        assert_eq!(messages[1]["kind"], "answer");
        assert_eq!(messages[1]["reply_to"], *question);
        assert_eq!(messages[2]["kind"], "comment");
        assert_eq!(messages[2]["reply_to"], *question);
        let note = messages[2]["body"].as_str().unwrap();
        assert!(
            note.starts_with("Knowledge proposal rejected") && note.contains(reason),
            "{note}"
        );
        let brief: String = f.db()?.connection().query_row(
            "SELECT brief FROM discussion_requests WHERE source_message=?1 AND state='ready'",
            [question.as_i64().unwrap()],
            |row| row.get(0),
        )?;
        assert!(brief.starts_with("Use atomic rename for checkpoints."));
    }
    assert_eq!(
        f.ok(&["knowledge", "search", "atomic", "--all"])?["entries"],
        serde_json::json!([])
    );
    f.ok(&["shutdown"])?;
    Ok(())
}

#[test]
fn knowledge_schedule_cli_sets_hours_and_disables_review() -> Result {
    use std::time::{SystemTime, UNIX_EPOCH};

    let f = Fixture::new()?;
    let now = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    };
    let before = now();
    let set = f.ok(&["knowledge", "schedule", "--hours", "3"])?;
    let after = now();
    let interval = 3 * 3_600_000;
    assert_eq!(set["schedule"]["interval_ms"], interval);
    let due = set["schedule"]["due_at_ms"].as_i64().unwrap();
    assert!((before + interval..=after + interval).contains(&due));
    assert_eq!(f.ok(&["knowledge", "schedule"])?, set);
    assert_eq!(f.ok(&["knowledge", "schedule", "--hours", "3"])?, set);

    let disabled = f.ok(&["knowledge", "schedule", "--hours", "0"])?;
    assert_eq!(disabled["schedule"]["interval_ms"], 0);
    assert!(disabled["schedule"]["due_at_ms"].is_null());
    assert_eq!(f.ok(&["knowledge", "schedule"])?, disabled);
    f.ok(&["shutdown"])?;
    Ok(())
}

#[test]
fn periodic_review_narrows_shared_advice_and_keeps_the_project_card() -> Result {
    let f = Fixture::new()?;
    let other = f.second_project("another")?;
    f.ok(&[
        "model-default",
        "planning",
        "--provider",
        "codex",
        "--model",
        "planning",
    ])?;
    fs::write(
        f.root.join("README.md"),
        "Atomic rename applies only to the current project's checkpoint layout.\n",
    )?;
    let id = propose(&f, "file", "README.md", "Use atomic rename for checkpoints")?;
    save(&f, &f.root, &id, &["--scope", "instance"])?;
    assert_eq!(
        f.ok_in(&other, &["knowledge", "get", &id])?["scope"],
        "instance"
    );
    fs::write(f.scratch.path().join("shared-maintenance-id"), &id)?;
    support::write_executable(
        &f.scratch.path().join("bin/codex"),
        r#"#!/bin/sh
set -eu
prompt=$(cat)
id=$(cat "$HOME/shared-maintenance-id")
case "$prompt" in *'"publication":'*) ;; *) exit 9 ;; esac
case "$prompt" in *"only to the current project"*) ;; *) exit 9 ;; esac
printf '%s\n' '{"type":"thread.started","thread_id":"shared-maintenance"}'
printf '{"type":"item.completed","item":{"type":"agent_message","text":"{\\"decisions\\":[{\\"id\\":\\"%s\\",\\"action\\":\\"narrow_shared\\",\\"source_index\\":1,\\"related_id\\":null,\\"reason\\":\\"The evidence limits this technique to one checkpoint layout.\\"}]}"}}\n' "$id"
printf '%s\n' '{"type":"turn.completed","usage":{}}'
"#,
    )?;
    f.ok(&["shutdown"])?;
    f.db()?
        .connection()
        .execute("UPDATE knowledge_catalogs SET due_at_ms=1", [])?;
    f.ok(&["knowledge", "schedule"])?;
    support::eventually("periodic sharing decision", || {
        let card = f.ok(&["knowledge", "get", &id, "--all"])?;
        let schedule = f.ok(&["knowledge", "schedule"])?;
        assert!(schedule["schedule"]["last_error"].is_null(), "{schedule}");
        Ok((card["publication"]["status"] == "withdrawn").then_some(card))
    })?;
    missing(&f, &other, &id)?;
    assert_eq!(
        f.ok_in(&other, &["knowledge", "search", "atomic"])?["entries"],
        serde_json::json!([])
    );
    let local = f.ok(&["knowledge", "get", &id, "--all"])?;
    assert_eq!(local["status"], "active");
    assert!(
        local["history"]
            .as_array()
            .unwrap()
            .iter()
            .any(|record| record["action"] == "sharing_narrowed_to_project"
                && record["actor_kind"] == "ai")
    );
    f.ok(&["shutdown"])?;
    Ok(())
}
