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
    let mut run = Running(
        f.process()
            .args(["run", "--one"])
            .stdout(Stdio::null())
            .spawn()?,
    );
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
