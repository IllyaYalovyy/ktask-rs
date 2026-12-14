use crate::support::{self, Result, Terminal};
use rusqlite::Connection;
use std::{fs, os::unix::fs::symlink, path::Path};

const BINARY: &str = env!("CARGO_BIN_EXE_ktask-dev");
const SCHEMA: &str = include_str!("../../migrations/0001_relational_state.sql");
const RETIRED: &str = include_str!("../fixtures/retired_agent_tables.sql");
const WAITING: &str = "Waiting for another ktask process";
const UPDATING: &str = "Updating database";

fn project(root: &Path, schema: &str) -> Result<Connection> {
    let state = root.join("state/ktask-dev");
    fs::create_dir_all(&state)?;
    let db = Connection::open(state.join("ktask.sqlite3"))?;
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA application_id = 0x4b54534b;")?;
    db.execute_batch(schema)?;
    db.execute(
        "INSERT INTO projects(id,name,root_path,created_at_ms) VALUES (1,'Startup project',?1,1)",
        [root.as_os_str().as_encoded_bytes()],
    )?;
    db.execute_batch(
        "CREATE TABLE schema_migrations (
             version INTEGER PRIMARY KEY CHECK (version > 0),
             name TEXT NOT NULL UNIQUE, sql TEXT NOT NULL,
             applied_at_ms INTEGER NOT NULL CHECK (applied_at_ms >= 0)
         ) STRICT;
         INSERT INTO tasks(id,project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms)
             VALUES (1,1,'8','ready','human',1,1);
         INSERT INTO task_revisions(task_id,revision,lifecycle,kind,title,goal,
                 created_by_kind,created_by,created_at_ms,decided_at_ms,decided_by_kind,decided_by)
             VALUES (1,1,'ready','ai','Stored startup task','Keep this task','human','owner',1,1,'human','owner');
         INSERT INTO attempts(id,project_id,task_id,revision,number,state,execution_token,started_at_ms)
             VALUES (1,1,1,1,1,'paused','startup-fixture',1);
         INSERT INTO attempt_output VALUES (1,1,'stdout',1,'retained output');
         INSERT INTO instance_storage_admission
             (id,projected_bytes,projected_files,generation,known_bytes,known_files)
             VALUES (1,0,0,0,0,0);",
    )?;
    db.execute(
        "INSERT INTO schema_migrations VALUES (1,'0001_relational_state',?1,1)",
        [schema],
    )?;
    Ok(db)
}

fn current(screen: &str) -> bool {
    screen.contains("#1 Stored startup task") && screen.contains("Keep this task")
}

fn recorded_schema(db: &Connection) -> rusqlite::Result<String> {
    db.query_row("SELECT sql FROM schema_migrations", [], |row| row.get(0))
}

#[test]
fn an_upgrading_launch_waits_for_a_writer_and_discards_loading_input() -> Result {
    let old = SCHEMA.replace(
        "    content TEXT NOT NULL,",
        "    content TEXT NOT NULL DEFAULT '',",
    );
    assert_ne!(old, SCHEMA);
    for (cols, rows) in [(70, 22), (120, 34)] {
        for mouse in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path();
            let mut db = project(root, &old)?;
            let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            writer.execute("UPDATE projects SET created_at_ms=2 WHERE id=1", [])?;

            let mut cancelled = Terminal::open_real(BINARY, root, cols, rows)?;
            cancelled.show_loading_frames(true);
            cancelled.screen("the upgrade is waiting on the other process", |s| {
                s.contains(UPDATING) && s.contains(WAITING)
            })?;
            assert!(
                String::from_utf8_lossy(&cancelled.output_bytes()).contains("Opening database")
            );
            if mouse {
                cancelled.click("q Quit")?;
            } else {
                cancelled.send("q")?;
            }
            cancelled.finish()?;
            assert_eq!(recorded_schema(&writer)?, old);

            let mut terminal = Terminal::open_real(BINARY, root, cols, rows)?;
            terminal.show_loading_frames(true);
            let waiting = |screen: &str| screen.contains(UPDATING) && screen.contains(WAITING);
            terminal.screen("retry waits on the same writer", waiting)?;
            if mouse {
                // A click where Queue will be when the workspace appears.
                terminal.send("\x1b[<0;16;2M\x1b[<0;16;2m")?;
            } else {
                terminal.send("2")?;
            }
            let loading = terminal.still("loading consumes the input", waiting)?;
            support::record("UPGRADE WAITING", mouse, &loading);
            writer.commit()?;
            terminal.show_loading_frames(false);
            let loaded = terminal.screen("upgrade finishes on Current", current)?;
            support::record("AFTER UPGRADE", mouse, &loaded);
            assert_eq!(recorded_schema(&db)?, SCHEMA);
            let output: String = db.query_row(
                "SELECT content FROM attempt_output WHERE attempt_id=1 AND sequence=1",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(output, "retained output");
            terminal.send("q")?;
            terminal.finish()?;
            let log = fs::read_to_string(root.join("state/ktask-dev/tui-startup.log"))?;
            assert!(log.contains("Updating database:"));
            assert!(log.contains("Waiting for another ktask process:"));
            assert!(log.contains("Drawing first data frame:"));
            assert!(log.contains("(cancelled)"));
        }
    }
    Ok(())
}

#[test]
fn a_current_database_opens_while_a_writer_holds_its_transaction() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let mut db = project(root, SCHEMA)?;
    let mut idle = Terminal::open_real(BINARY, root, 80, 24)?;
    let expected = idle.screen("normal launch opens Current", current)?;
    idle.send("q")?;
    idle.finish()?;

    let writer = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    writer.execute(
        "UPDATE task_revisions SET title='Uncommitted title' WHERE task_id=1",
        [],
    )?;
    let mut concurrent = Terminal::open_real(BINARY, root, 80, 24)?;
    let loaded = concurrent.screen("Current opens before the writer commits", current)?;
    assert_eq!(loaded, expected);
    concurrent.send("q")?;
    concurrent.finish()?;
    writer.rollback()?;
    Ok(())
}

#[test]
fn real_opens_remove_only_retired_investigation_files() -> Result {
    let old = format!("{SCHEMA}\n{RETIRED}");
    for (schema, cols, rows, mouse) in [(old.as_str(), 70, 22, false), (SCHEMA, 120, 34, true)] {
        for tui in [false, true] {
            let sandbox = support::sandbox()?;
            let root = sandbox.path();
            let db = project(root, schema)?;
            let obsolete = root.join("state/ktask-dev/investigations");
            fs::create_dir(&obsolete)?;
            fs::write(obsolete.join("1.log"), "retired report")?;
            fs::write(obsolete.join("2.lock"), "retired lock")?;

            let kept = [
                "state/ktask-dev/investigations-neighbor/1.log",
                "config/ktask-dev/investigations/1.log",
                "cache/ktask-dev/investigations/1.log",
                "investigations/1.log",
            ];
            for name in kept {
                let path = root.join(name);
                fs::create_dir_all(path.parent().unwrap())?;
                fs::write(path, name)?;
            }
            symlink(root.join("investigations"), obsolete.join("external"))?;

            if tui {
                let mut demo = Terminal::open_at(BINARY, root, cols, rows)?;
                demo.screen("demo opens without retiring stored files", |s| {
                    s.starts_with(" demo workspace : ")
                })?;
                demo.send("q")?;
                demo.finish()?;
                assert_eq!(
                    fs::read_to_string(obsolete.join("1.log"))?,
                    "retired report"
                );
                assert_eq!(fs::read_to_string(obsolete.join("2.lock"))?, "retired lock");
                assert_eq!(recorded_schema(&db)?, schema);

                let mut terminal = Terminal::open_real(BINARY, root, cols, rows)?;
                terminal.screen("real workspace opens with its stored task", current)?;
                if mouse {
                    terminal.click_action("q Quit")?;
                } else {
                    terminal.send("q")?;
                }
                terminal.finish()?;
            } else {
                let output = super::cli::process(BINARY, root)
                    .args(["--json", "current"])
                    .output()?;
                let reply = super::cli::json_result(output, 0)?;
                assert_eq!(reply["data"]["title"], "Stored startup task");
            }

            assert!(!obsolete.try_exists()?);
            assert_eq!(recorded_schema(&db)?, SCHEMA);
            for name in kept {
                assert_eq!(fs::read_to_string(root.join(name))?, name);
            }
        }
    }
    Ok(())
}

#[test]
fn failed_investigation_cleanup_is_visible_and_retried_on_open() -> Result {
    let sandbox = support::sandbox()?;
    let root = sandbox.path();
    let db = project(root, &format!("{SCHEMA}\n{RETIRED}"))?;
    let obsolete = root.join("state/ktask-dev/investigations");
    // A regular file at the reserved path makes recursive removal fail regardless of uid.
    fs::write(&obsolete, "obstruction")?;
    let warning = "Could not remove the retired investigations folder";
    let command = || {
        super::cli::process(BINARY, root)
            .args(["--json", "current"])
            .output()
    };
    let mut output = command()?;
    let diagnostic = String::from_utf8(std::mem::take(&mut output.stderr))?;
    assert!(diagnostic.contains(warning), "{diagnostic}");
    assert!(diagnostic.contains("Not a directory"), "{diagnostic}");
    let reply = super::cli::json_result(output, 0)?;
    assert_eq!(reply["data"]["title"], "Stored startup task");
    assert_eq!(recorded_schema(&db)?, SCHEMA);

    let missing = super::cli::process(BINARY, root)
        .args(["--json", "show", "999"])
        .output()?;
    let reply = super::cli::json_result(missing, 3)?;
    assert_eq!(reply["error"]["code"], "not_found");
    assert!(
        reply["error"]["message"]
            .as_str()
            .unwrap()
            .contains(warning)
    );

    let mut terminal = Terminal::open_real(BINARY, root, 70, 22)?;
    terminal.screen("workspace visibly warns and still opens", |s| {
        current(s) && s.contains(warning) && s.contains("Not a directory")
    })?;
    terminal.send("q")?;
    terminal.finish()?;
    assert_eq!(fs::read_to_string(&obsolete)?, "obstruction");

    fs::remove_file(&obsolete)?;
    fs::create_dir(&obsolete)?;
    fs::write(obsolete.join("1.log"), "retired report")?;
    super::cli::json_result(command()?, 0)?;
    assert!(!obsolete.try_exists()?);
    Ok(())
}
