use crate::support::{self, Result, Terminal};
use rusqlite::Connection;
use serde_json::Value;
use std::{fs, os::unix::ffi::OsStrExt, path::Path, process::Command};

const PREVIOUS_V1: &str = include_str!("../fixtures/previous_v1.sql");
const PREVIOUS_DATABASE: &[u8] = include_bytes!("../fixtures/previous_v1.sqlite3");
const RETIRED_AGENT_TABLES: &str = include_str!("../fixtures/retired_agent_tables.sql");
const CURRENT_V1: &str = include_str!("../../migrations/0001_relational_state.sql");
const BINARY: &str = env!("CARGO_BIN_EXE_ktask-dev");

fn database(root: &Path) -> Result<Connection> {
    let state = root.join("state/ktask-dev");
    fs::create_dir_all(&state)?;
    let db_path = state.join("ktask.sqlite3");
    fs::write(&db_path, PREVIOUS_DATABASE)?;
    let db = Connection::open(db_path)?;
    // The binary-created project lived in the fixture builder's private sandbox.
    db.execute(
        "UPDATE projects SET root_path = ?1",
        [root.as_os_str().as_bytes()],
    )?;
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        PREVIOUS_V1
    );
    Ok(db)
}

fn run(binary: &Path, root: &Path, args: &[&str]) -> Result<std::process::Output> {
    Ok(Command::new(binary)
        .arg("--json")
        .args(args)
        .env_clear()
        .env("HOME", root)
        .env("XDG_STATE_HOME", root.join("state"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_CACHE_HOME", root.join("cache"))
        .env("XDG_RUNTIME_DIR", root.join("runtime"))
        .env("TMPDIR", root)
        .current_dir(root)
        .output()?)
}

fn retained_data(db: &Connection) -> Result<Vec<Vec<Vec<rusqlite::types::Value>>>> {
    let mut data = Vec::new();
    for table in ["tasks", "task_revisions", "attempts", "events"] {
        let columns = match table {
            "tasks" => {
                "id,project_id,order_key,lifecycle,origin,row_version,created_at_ms,updated_at_ms,closed_at_ms,resolution_reason,resolved_by_kind,resolved_by"
            }
            "task_revisions" => {
                "task_id,revision,lifecycle,kind,title,goal,change_reason,created_by_kind,created_by,attempt_limit,attempt_timeout_ms,created_at_ms,decided_at_ms,decided_by_kind,decided_by"
            }
            "attempts" => {
                "id,project_id,task_id,revision,number,state,execution_token,started_at_ms,finished_at_ms,active_ms,wait_reason,waiting_since_ms,resume_at_ms,outcome,failure_category,base_commit,head_commit,report"
            }
            _ => "id,project_id,task_id,attempt_id,occurred_at_ms,kind,level,message",
        };
        let mut query = db.prepare(&format!("SELECT {columns} FROM {table} ORDER BY rowid"))?;
        data.push(
            query
                .query_map([], |row| {
                    (0..row.as_ref().column_count())
                        .map(|index| row.get(index))
                        .collect()
                })?
                .collect::<rusqlite::Result<_>>()?,
        );
    }
    Ok(data)
}

#[test]
fn v1_reopens_with_running_legacy_report_and_fix_and_keeps_project_data() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let state = root.join("state/ktask-dev");
    fs::create_dir_all(&state)?;
    let db_path = state.join("ktask.sqlite3");
    let db = Connection::open(&db_path)?;
    let old = format!(
        "{}\n{RETIRED_AGENT_TABLES}",
        CURRENT_V1.replace(
            "('planning', 'execution', 'review', 'validation', 'remediation', 'ops')",
            "('planning', 'execution', 'review', 'validation', 'remediation', 'operator')",
        )
    );
    db.execute_batch(&old)?;
    db.execute_batch(
        "PRAGMA application_id = 0x4b54534b;
         PRAGMA foreign_keys = ON;
         CREATE TABLE schema_migrations (
             version INTEGER PRIMARY KEY CHECK (version > 0),
             name TEXT NOT NULL UNIQUE,
             sql TEXT NOT NULL,
             applied_at_ms INTEGER NOT NULL CHECK (applied_at_ms >= 0)
         ) STRICT;
         INSERT INTO model_profiles(id,name,created_at_ms,updated_at_ms) VALUES
             (1,'Mixed roles',1,1), (2,'Former operator only',1,1);",
    )?;
    db.execute(
        "INSERT INTO schema_migrations VALUES (1,'0001_relational_state',?1,1)",
        [&old],
    )?;
    for (id, kind) in [(1, "report"), (2, "fix")] {
        db.execute(
            "INSERT INTO projects(id,name,root_path,created_at_ms,profile_id) VALUES (?1,?2,?3,1,?1)",
            rusqlite::params![id, kind, root.join(kind).as_os_str().as_bytes()],
        )?;
        db.execute(
            "INSERT INTO investigations(id,project_id,kind,requester_kind,requester,provider,model,
                 state,time_limit_ms,cost_limit_microusd,started_at_ms)
             VALUES (?1,?1,?2,'human','owner','codex','legacy','running',10000,10000,0)",
            rusqlite::params![id, kind],
        )?;
    }
    db.execute_batch(
        "INSERT INTO tasks(id,project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms,closed_at_ms)
             VALUES (1,1,'8','succeeded','human',1,2,2);
         INSERT INTO task_revisions(task_id,revision,lifecycle,kind,title,goal,
                 created_by_kind,created_by,created_at_ms,decided_at_ms,decided_by_kind,decided_by)
             VALUES (1,1,'ready','ai','Retained task','Keep history','human','owner',1,1,'human','owner');
         INSERT INTO attempts(id,project_id,task_id,revision,number,state,execution_token,
                 started_at_ms,finished_at_ms,outcome)
             VALUES (1,1,1,1,1,'succeeded','task-token',1,2,'Retained result');
         UPDATE investigations SET task_id=1 WHERE id=1;
         INSERT INTO agent_fixes(investigation_id,resume,token) VALUES (2,0,'old-token');
         INSERT INTO investigation_progress VALUES (1,1,0,'status','Started');
         INSERT INTO project_investigation_limits(project_id,row_version,time_limit_ms,cost_limit_microusd)
             VALUES (1,1,10000,10000);
         INSERT INTO events(project_id,task_id,attempt_id,occurred_at_ms,kind,level,message)
             VALUES (1,1,1,2,'fixture','info','Retained project event');
         INSERT INTO default_models VALUES
             ('planning','codex','kept-default','low'), ('operator','codex','legacy',NULL);
         INSERT INTO project_models VALUES
             (1,'execution','codex','kept-project',NULL), (1,'operator','codex','legacy',NULL);
         INSERT INTO model_profile_roles VALUES
             (1,'review','claude','kept-profile','high'), (1,'operator','codex','legacy',NULL),
             (2,'operator','codex','legacy',NULL);",
    )?;
    let before = retained_data(&db)?;
    drop(db);

    // The first shutdown opens the old database. The following commands reopen it.
    for args in [&["shutdown"][..], &["pause", "--all"], &["projects"]] {
        let result = run(Path::new(BINARY), root, args)?;
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let reply: Value = serde_json::from_slice(&result.stdout)?;
        assert!(reply["data"].get("investigations").is_none());
    }
    let db = Connection::open(&db_path)?;
    assert_eq!(before, retained_data(&db)?);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        CURRENT_V1
    );
    for statement in RETIRED_AGENT_TABLES
        .lines()
        .filter_map(|line| line.strip_prefix("CREATE TABLE "))
    {
        let table = statement.split_whitespace().next().unwrap();
        assert!(
            !db.prepare("SELECT 1 FROM sqlite_schema WHERE name=?1")?
                .exists([table])?,
            "{table}"
        );
    }
    for (table, expected) in [
        ("default_models", "kept-default"),
        ("project_models", "kept-project"),
        ("model_profile_roles", "kept-profile"),
    ] {
        let models = db
            .prepare(&format!("SELECT model FROM {table}"))?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(models, [expected], "{table}");
    }
    assert_eq!(
        db.query_row("SELECT profile_id FROM projects WHERE id=2", [], |row| row
            .get::<_, i64>(
            0
        ))?,
        2
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn previous_v1_opens_in_real_binary_with_history_and_tui_screen() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let db = database(root)?;
    let db_path = root.join("state/ktask-dev/ktask.sqlite3");
    let before = retained_data(&db)?;
    drop(db);
    let result = run(Path::new(BINARY), root, &["show", "1"])?;
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let reply: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(reply["ok"], true);
    assert_eq!(reply["data"]["stop_after_completion"], false);
    assert_eq!(reply["data"]["definition"]["check_runs"], 1);
    assert_eq!(reply["data"]["discussion_messages"], 0);
    assert_eq!(reply["data"]["new_discussion_messages"], 0);
    let db = Connection::open(&db_path)?;
    assert_eq!(before, retained_data(&db)?);
    for table in ["tasks", "task_revisions", "attempts"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| row
                .get::<_, i64>(0))?,
            1,
            "{table}"
        );
    }
    assert_eq!(
        db.query_row("SELECT title FROM task_revisions", [], |row| row
            .get::<_, String>(0))?,
        "Retained task"
    );
    assert_eq!(
        db.query_row("SELECT outcome FROM attempts", [], |row| row
            .get::<_, String>(0))?,
        "Old result"
    );
    assert_eq!(
        db.query_row(
            "SELECT message FROM events WHERE message = 'Retained event'",
            [],
            |row| row.get::<_, String>(0)
        )?,
        "Retained event"
    );
    assert_eq!(
        db.query_row(
            "SELECT workflow_key FROM events WHERE message = 'Retained event'",
            [],
            |row| row.get::<_, Option<String>>(0),
        )?,
        None
    );
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        include_str!("../../migrations/0001_relational_state.sql")
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'ix_revisions_ready'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );
    // The in-place edit reaches existing databases: docs is allowed, the old row is untouched.
    assert!(
        db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name = 'task_revisions'",
            [],
            |row| row.get::<_, String>(0)
        )?
        .contains("kind IN ('ai', 'human', 'docs')")
    );
    assert_eq!(
        db.query_row("SELECT kind FROM task_revisions", [], |row| row
            .get::<_, String>(0))?,
        "ai"
    );
    drop(db);

    let mut terminal = Terminal::open_real(BINARY, root, 80, 25)?;
    let screen = terminal.screen("retained current task", |screen| {
        screen.contains("Retained task") && screen.contains(" : ✗ #1 ")
    })?;
    crate::support::record("RECONCILED CURRENT SCREEN", false, &screen);
    terminal.send("g")?;
    let legacy = terminal.screen("legacy stage duration is unknown", |s| {
        s.contains("Attempt workflow") && s.contains("time unknown")
    })?;
    crate::support::record("LEGACY WORKFLOW TIMING", false, &legacy);
    terminal.send("\x1b")?;
    terminal.screen("legacy workflow closed", |s| {
        !s.contains("Attempt workflow")
    })?;
    terminal.send("q")?;
    terminal.finish()?;
    Ok(())
}

#[test]
fn incompatible_v1_is_refused_without_changes_by_real_binary() -> Result {
    let scratch = support::sandbox()?;
    let root = scratch.path();
    let db = database(root)?;
    db.execute("CREATE INDEX unexpected_live_index ON tasks(id)", [])?;
    let before: Vec<(String, String)> = {
        let mut query =
            db.prepare("SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")?;
        query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    let previous_attempt: String =
        db.query_row("SELECT execution_token FROM attempts", [], |row| row.get(0))?;
    drop(db);
    let result = run(Path::new(BINARY), root, &["show", "1"])?;
    assert_eq!(result.status.code(), Some(1));
    assert!(result.stdout.is_empty());
    let reply: Value = serde_json::from_slice(&result.stderr)?;
    assert_eq!(reply["error"]["code"], "incompatible_database");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("database left unchanged"), "{message}");
    assert!(message.contains("previous binary"), "{message}");
    let db = Connection::open(root.join("state/ktask-dev/ktask.sqlite3"))?;
    let after: Vec<(String, String)> = {
        let mut query =
            db.prepare("SELECT name, sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")?;
        query
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    assert_eq!(before, after);
    assert_eq!(
        db.query_row("SELECT execution_token FROM attempts", [], |row| row
            .get::<_, String>(0))?,
        previous_attempt
    );
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        PREVIOUS_V1
    );
    Ok(())
}
