use rusqlite::Connection;

use super::{ALL, Migration, apply};
use crate::{scratch::Scratch, storage::Database};

type Result = std::result::Result<(), Box<dyn std::error::Error>>;

fn sandbox() -> std::io::Result<Scratch> {
    Scratch::new(&std::env::temp_dir().join("ktask-test-scratch"))
}

fn count(connection: &Connection, table: &str) -> i64 {
    connection
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn assert_legacy_columns_absent(
    connection: &Connection,
    table: &str,
    columns: &[&str],
) -> rusqlite::Result<()> {
    let mut column_exists = connection
        .prepare("SELECT 1 FROM pragma_table_xinfo(?1) WHERE name = ?2 COLLATE NOCASE")?;
    for column in columns {
        assert!(
            !column_exists.exists([table, *column])?,
            "legacy schema unexpectedly contains {table}.{column}"
        );
    }
    Ok(())
}

#[test]
fn upgrade_preserves_existing_data_and_downgrade_is_rejected() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('Keep me', x'2f776f726b', 1)",
        [],
    )?;
    let future = [
        Migration {
            name: ALL[0].name,
            sql: ALL[0].sql,
        },
        Migration {
            name: "0002_test_upgrade",
            sql: "ALTER TABLE projects ADD COLUMN archived_at_ms INTEGER CHECK (archived_at_ms >= created_at_ms);",
        },
    ];
    apply(db, &future)?;
    apply(db, &future)?;
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(count(db, "schema_migrations"), 2);
    assert_eq!(
        db.query_row("SELECT name FROM projects", [], |r| r.get::<_, String>(0))?,
        "Keep me"
    );
    assert!(
        db.query_row("SELECT archived_at_ms FROM projects", [], |r| r
            .get::<_, Option<i64>>(0))?
            .is_none()
    );
    assert!(
        apply(db, ALL)
            .unwrap_err()
            .to_string()
            .contains("newer schema")
    );
    assert_eq!(count(db, "projects"), 1);
    Ok(())
}

#[test]
fn failed_upgrade_rolls_back_ddl_data_and_migration_ledger() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('Keep me', x'2f776f726b', 1)",
        [],
    )?;
    let broken = [
        Migration {
            name: ALL[0].name,
            sql: ALL[0].sql,
        },
        Migration {
            name: "0002_broken",
            sql: "CREATE TABLE should_not_survive(id INTEGER) STRICT; DELETE FROM projects; INSERT INTO missing_table VALUES (1);",
        },
    ];
    assert!(apply(db, &broken).is_err());
    assert!(db.prepare("SELECT * FROM should_not_survive").is_err());
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(count(db, "schema_migrations"), 1);
    drop(store);
    assert_eq!(
        count(Database::open_in(scratch.path())?.connection(), "projects"),
        1
    );
    Ok(())
}

#[test]
fn unrecognized_missing_and_foreign_migrations_are_not_reset_or_adopted() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "UPDATE schema_migrations SET sql = sql || ' DROP TABLE projects;'",
        [],
    )?;
    assert!(
        apply(db, ALL)
            .unwrap_err()
            .to_string()
            .contains("cannot reconcile")
    );
    db.execute("UPDATE schema_migrations SET sql = ?1", [ALL[0].sql])?;
    db.execute("UPDATE schema_migrations SET version = 2", [])?;
    assert!(
        apply(db, ALL)
            .unwrap_err()
            .to_string()
            .contains("unrecognized")
    );
    db.execute("UPDATE schema_migrations SET version = 1", [])?;
    db.execute("DELETE FROM schema_migrations", [])?;
    assert!(apply(db, ALL).is_err());
    assert_eq!(count(db, "projects"), 0);

    let foreign_root = scratch.path().join("foreign");
    std::fs::create_dir(&foreign_root)?;
    let foreign = Connection::open(foreign_root.join("ktask.sqlite3"))?;
    foreign.execute_batch(
        "CREATE TABLE unrelated(value TEXT); INSERT INTO unrelated VALUES ('keep');",
    )?;
    assert!(Database::open_in(&foreign_root).is_err());
    assert_eq!(count(&foreign, "unrelated"), 1);
    assert_eq!(
        foreign.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))?,
        0
    );
    foreign.pragma_update(None, "application_id", 12345)?;
    assert!(Database::open_in(&foreign_root).is_err());
    assert_eq!(count(&foreign, "unrelated"), 1);
    Ok(())
}

#[test]
fn v1_reconciliation_copies_data_and_rejects_incompatible_columns() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('kept', x'2f776f726b', 1)",
        [],
    )?;
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('removed', x'2f6f6c64', 1)",
        [],
    )?;
    db.execute("DELETE FROM projects WHERE name = 'removed'", [])?;
    let old = ALL[0].sql.replace(
        "CREATE INDEX ix_revisions_ready ON task_revisions(task_id, lifecycle, revision DESC);\n",
        "",
    );
    assert_ne!(old, ALL[0].sql);
    db.execute("DROP INDEX ix_revisions_ready", [])?;
    db.execute("UPDATE schema_migrations SET sql = ?1", [&old])?;
    apply(db, ALL)?;
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        ALL[0].sql
    );
    assert_eq!(count(db, "schema_migrations"), 1);
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('next', x'2f6e657874', 1)",
        [],
    )?;
    assert_eq!(
        db.last_insert_rowid(),
        3,
        "AUTOINCREMENT must not reuse deleted IDs"
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'ix_revisions_ready'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        1
    );

    // The recorded definition is still genuine, but a required new column has
    // no value for an existing project. The entire attempted rebuild rolls back.
    let incompatible =
        Box::leak(with_project_column("required_new TEXT NOT NULL").into_boxed_str());
    let newer = [Migration {
        name: ALL[0].name,
        sql: incompatible,
    }];
    let message = apply(db, &newer).unwrap_err().to_string();
    assert!(message.contains("cannot reconcile schema 1"), "{message}");
    assert!(message.contains("previous binary"), "{message}");
    assert_eq!(count(db, "projects"), 2);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        ALL[0].sql
    );
    assert!(db.prepare("SELECT required_new FROM projects").is_err());
    Ok(())
}

#[test]
fn v1_reconciliation_preserves_a_requirement_without_a_version_reason() -> Result {
    let sql = ALL[0].sql.lines()
        .filter(|line| !(line.starts_with("    version_bound TEXT")
            || line.starts_with("    version_reason TEXT")
            || line.starts_with("    version_dropped INTEGER")
            || line.starts_with("    CHECK (required_version IS NOT NULL")
            || line.starts_with("    CHECK (version_bound='minimum'")))
        .map(|line| if line.starts_with("CREATE UNIQUE INDEX ux_task_requirement_identity") {
            "CREATE UNIQUE INDEX ux_task_requirement_identity ON task_requirements(task_id, kind, item, coalesce(required_version,''), scope, stage);"
        } else { line })
        .collect::<Vec<_>>()
        .join("\n")
        // The removed checks ended the table: the line before them now ends it.
        .replace(
            "REFERENCES attempts(id, task_id),\n) STRICT;",
            "REFERENCES attempts(id, task_id)\n) STRICT;",
        );
    let mut db = Connection::open_in_memory()?;
    apply(
        &mut db,
        &[Migration {
            name: ALL[0].name,
            sql: Box::leak(sql.into_boxed_str()),
        }],
    )?;
    assert_legacy_columns_absent(
        &db,
        "task_requirements",
        &["version_bound", "version_reason", "version_dropped"],
    )?;
    db.execute_batch(
        "INSERT INTO projects(name,root_path,created_at_ms) VALUES ('project',x'2f70726f6a656374',1);
         INSERT INTO tasks(project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms)
              VALUES (1,'1','ready','human',1,1);
         INSERT INTO task_requirements(id,project_id,task_id,kind,item,required_version,scope,stage,
              reproduction,requested_by_kind,requested_by,state,observed,created_at_ms)
              VALUES (9,1,1,'executable','tool','1.2.3','project','baseline',
                      'tool missing','human','owner','waiting','MISSING: tool',1);",
    )?;
    for _ in 0..2 {
        apply(&mut db, ALL)?;
        assert_eq!(count(&db, "schema_migrations"), 1);
        assert_eq!(db.query_row(
            "SELECT id, required_version, version_bound, version_reason, version_dropped, state, observed FROM task_requirements",
            [], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?, r.get::<_, bool>(4)?, r.get::<_, String>(5)?, r.get::<_, String>(6)?)),
        )?, (9, "1.2.3".into(), "minimum".into(), None, false, "waiting".into(), "MISSING: tool".into()));
    }
    Ok(())
}

#[test]
fn v1_reconciliation_makes_knowledge_strict_and_preserves_linked_rows() -> Result {
    let scratch = sandbox()?;
    let path = scratch.path().join("knowledge.sqlite3");
    let mut db = Connection::open(&path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    let current = ALL[0].sql;
    let start = current.find("-- Project-owned guidance.").unwrap();
    let end = current.find("CREATE TABLE revision_models").unwrap();
    let legacy_tables = current[start..end]
        .replace(") STRICT;", ");")
        .replace(
            "interval_ms INTEGER NOT NULL",
            "interval_ms INTEGER NOT NULL DEFAULT 604800000",
        )
        .replace(
            "    source_review_only INTEGER NOT NULL DEFAULT 0 CHECK (source_review_only IN (0,1)),\n",
            "",
        )
        .replace(
            "    source_withheld INTEGER NOT NULL DEFAULT 0 CHECK (source_withheld IN (0,1)),\n",
            "",
        )
        .replace(
            "    source_review_pending INTEGER NOT NULL DEFAULT 0 CHECK (source_review_pending IN (0,1)),\n",
            "",
        )
        .replace("    previous_wording_digest TEXT,\n", "");
    let legacy = format!("{}{legacy_tables}{}", &current[..start], &current[end..]);
    let previous = [Migration {
        name: ALL[0].name,
        sql: Box::leak(legacy.into_boxed_str()),
    }];
    apply(&mut db, &previous)?;
    db.execute_batch(
        "INSERT INTO projects(id,name,root_path,created_at_ms) VALUES
             (1,'Source',x'2f736f75726365',1),(2,'Reader',x'2f726561646572',2);
         INSERT INTO knowledge_catalogs(project_id,due_at_ms) VALUES (1,30);
         INSERT INTO knowledge_entries(project_id,id,origin_id,origin,origin_project,author_kind,author,
             kind,topic,title,applicability,version_scope,environment_scope,guidance,reusable_because,
             status,created_at_ms,reason)
         SELECT 1,'a','a',origin,'Source','human','owner','fix','checkpoint','Checkpoints',
             'Local files','','','Rename first','Shared recovery','active',10,'Reviewed'
             FROM knowledge_catalogs WHERE project_id=1;
         INSERT INTO knowledge_entries
         SELECT project_id,'b',origin_id,origin,origin_project,author_kind,author,kind,topic,title,
             applicability,version_scope,environment_scope,guidance,reusable_because,
             'conflicted',20,reviewed_at_ms,source_checked_at_ms,reason
             FROM knowledge_entries WHERE id='a';
         INSERT INTO knowledge_publications VALUES (1,'a','active','any','','','Published');
         INSERT INTO knowledge_publication_exceptions VALUES ('a',2);
         INSERT INTO knowledge_sources SELECT 1,'a',origin,'Source','file','readme','fingerprint',1
             FROM knowledge_catalogs WHERE project_id=1;
         INSERT INTO knowledge_conflicts VALUES (1,'a','b','Overlap');
         INSERT INTO knowledge_history VALUES (19,1,'a',20,'human','owner','active','Reviewed',NULL);
         INSERT INTO knowledge_imports VALUES (1,'digest','a');",
    )?;
    let strict_tables = |db: &Connection| -> rusqlite::Result<i64> {
        db.query_row(
            "SELECT count(*) FROM pragma_table_list WHERE name GLOB 'knowledge_*' AND strict=1",
            [],
            |row| row.get(0),
        )
    };
    assert_eq!(strict_tables(&db)?, 0);
    db.execute("UPDATE knowledge_history SET reason=x'01'", [])?;
    assert!(apply(&mut db, ALL).is_err());
    assert_eq!(strict_tables(&db)?, 0);
    assert_eq!(count(&db, "knowledge_publication_exceptions"), 1);
    db.execute("UPDATE knowledge_history SET reason='Reviewed'", [])?;
    drop(db);

    let mut db = Connection::open(&path)?;
    db.pragma_update(None, "foreign_keys", true)?;
    apply(&mut db, ALL)?;
    apply(&mut db, ALL)?;
    for (table, rows) in [
        ("knowledge_catalogs", 1),
        ("knowledge_entries", 2),
        ("knowledge_publications", 1),
        ("knowledge_publication_exceptions", 1),
        ("knowledge_sources", 1),
        ("knowledge_conflicts", 1),
        ("knowledge_history", 1),
        ("knowledge_imports", 1),
    ] {
        assert_eq!(count(&db, table), rows, "{table}");
    }
    assert_eq!(strict_tables(&db)?, 8);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM knowledge_entries WHERE source_review_pending=0",
            [],
            |row| row.get::<_, i64>(0),
        )?,
        2
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    assert!(
        db.execute("UPDATE knowledge_history SET reason=x'01'", [])
            .is_err()
    );
    assert_eq!(
        db.query_row(
            "SELECT reason,previous_wording_digest FROM knowledge_history WHERE seq=19",
            [],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        )?,
        ("Reviewed".into(), None)
    );
    Ok(())
}

#[test]
fn v1_reconciliation_adds_nullable_column_without_losing_rows() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms, transcript_recovery_cursor)
         VALUES ('kept', x'2f776f726b', 1, 17)",
        [],
    )?;
    // A rebuilt table gets a new schema entry.
    let schema_entry = |db: &Connection, table: &str| -> rusqlite::Result<i64> {
        db.query_row(
            "SELECT rowid FROM sqlite_schema WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
    };
    let (projects_before, output_before) = (
        schema_entry(db, "projects")?,
        schema_entry(db, "attempt_output")?,
    );
    let edited = [Migration {
        name: ALL[0].name,
        sql: Box::leak(with_project_column("description TEXT").into_boxed_str()),
    }];
    apply(db, &edited)?;
    // Only the changed table is rebuilt; large unchanged tables stay where they are.
    assert_ne!(schema_entry(db, "projects")?, projects_before);
    assert_eq!(schema_entry(db, "attempt_output")?, output_before);
    assert_eq!(
        db.query_row(
            "SELECT name, description, transcript_recovery_cursor FROM projects",
            [],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?
            )),
        )?,
        ("kept".into(), None, 17)
    );
    assert_eq!(count(db, "schema_migrations"), 1);
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn v1_reconciliation_leaves_earlier_steps_without_a_release_or_prompt_hash() -> Result {
    let old: String = ALL[0]
        .sql
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            !line.starts_with("ktask_version TEXT") && !line.starts_with("prompt_hash TEXT")
        })
        .map(|line| format!("{line}\n"))
        .collect();
    let mut db = Connection::open_in_memory()?;
    let previous = Migration {
        name: ALL[0].name,
        sql: Box::leak(old.into_boxed_str()),
    };
    apply(&mut db, &[previous])?;
    assert_legacy_columns_absent(&db, "attempt_steps", &["ktask_version", "prompt_hash"])?;
    db.execute_batch(
        "INSERT INTO projects(id, name, root_path, created_at_ms) VALUES (1, 'kept', x'2f776f726b', 1);
         INSERT INTO tasks(id, project_id, order_key, lifecycle, origin, created_at_ms, updated_at_ms)
             VALUES (1, 1, '8', 'new', 'human', 1, 1);
         INSERT INTO task_revisions(task_id, revision, lifecycle, kind, title, goal, created_by_kind, created_by, created_at_ms)
             VALUES (1, 1, 'draft', 'ai', 'Task', 'Goal', 'ai', 'test', 1);
         INSERT INTO attempts(id, project_id, task_id, revision, number, state, execution_token, started_at_ms)
             VALUES (1, 1, 1, 1, 1, 'running', 'token', 1);
         INSERT INTO attempt_steps(attempt_id, project_id, task_id, revision, ordinal, role, state,
             command, working_directory, timeout_ms, started_at_ms, finished_at_ms)
             VALUES (1, 1, 1, 1, 1, 'check', 'succeeded', 'true', '.', 1000, 1, 2);",
    )?;

    apply(&mut db, ALL)?;

    assert_eq!(
        db.query_row(
            "SELECT command, ktask_version, prompt_hash FROM attempt_steps",
            [],
            |row| Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<String>>(2)?
            )),
        )?,
        ("true".into(), None, None)
    );
    Ok(())
}

#[test]
fn v1_registers_no_maintenance_authorization_for_existing_projects() -> Result {
    let scratch = sandbox()?;
    let prior = ALL[0]
        .sql
        .lines()
        .filter(|line| !line.trim_start().starts_with("cache_maintenance_"))
        .collect::<Vec<_>>()
        .join("\n");
    let mut db = Connection::open(scratch.path().join("ktask.sqlite3"))?;
    apply(
        &mut db,
        &[Migration {
            name: ALL[0].name,
            sql: Box::leak(prior.into_boxed_str()),
        }],
    )?;
    assert_legacy_columns_absent(
        &db,
        "projects",
        &[
            "cache_maintenance_command",
            "cache_maintenance_timeout_ms",
            "cache_maintenance_version",
        ],
    )?;
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms, transcript_recovery_cursor)
         VALUES ('kept', x'2f776f726b', 1, 17)",
        [],
    )?;
    drop(db);

    for _ in 0..2 {
        let db = Database::open_in(scratch.path())?;
        assert_eq!(
            db.connection().query_row(
                "SELECT name, transcript_recovery_cursor, cache_maintenance_command,
                        cache_maintenance_version, cache_maintenance_timeout_ms FROM projects",
                [],
                |r| Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?
                )),
            )?,
            ("kept".into(), 17, None, 0, 10_000),
        );
    }
    Ok(())
}

#[test]
fn v1_adds_cache_timeout_to_existing_opt_in_across_reopens() -> Result {
    let scratch = sandbox()?;
    let prior = ALL[0]
        .sql
        .lines()
        .filter(|line| {
            !line
                .trim_start()
                .starts_with("cache_maintenance_timeout_ms")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut db = Connection::open(scratch.path().join("ktask.sqlite3"))?;
    apply(
        &mut db,
        &[Migration {
            name: ALL[0].name,
            sql: Box::leak(prior.into_boxed_str()),
        }],
    )?;
    assert_legacy_columns_absent(&db, "projects", &["cache_maintenance_timeout_ms"])?;
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms, cache_maintenance_command, cache_maintenance_version)
         VALUES ('kept', x'2f776f726b', 1, 'make sweep', 7)",
        [],
    )?;
    drop(db);

    for _ in 0..2 {
        let db = Database::open_in(scratch.path())?;
        assert_eq!(
            db.connection().query_row(
                "SELECT cache_maintenance_command, cache_maintenance_version, cache_maintenance_timeout_ms
                 FROM projects WHERE name = 'kept'",
                [],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)),
            )?,
            ("make sweep".into(), 7, 10_000),
        );
    }
    Ok(())
}

#[test]
fn v1_keeps_executors_and_revisions_when_oversight_rows_are_retired() -> Result {
    let scratch = sandbox()?;
    let old: &str = Box::leak(
        ALL[0].sql.replace(
            "role TEXT NOT NULL CHECK (role = 'execution')",
            "role TEXT NOT NULL CHECK (role IN ('execution', 'review', 'validation', 'remediation'))",
        ).into_boxed_str(),
    );
    assert_ne!(old, ALL[0].sql, "legacy schema must allow oversight roles");
    let mut db = Connection::open(scratch.path().join("ktask.sqlite3"))?;
    apply(
        &mut db,
        &[Migration {
            name: ALL[0].name,
            sql: old,
        }],
    )?;
    db.execute_batch(
        "INSERT INTO projects(name,root_path,created_at_ms) VALUES ('project',x'2f776f726b',1);
         INSERT INTO tasks(id,project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms)
             VALUES (10,1,'1','new','human',1,1), (20,1,'2','new','human',1,1);
         INSERT INTO task_revisions(task_id, revision, lifecycle, kind, title, goal,
                                    created_by_kind, created_by, created_at_ms)
             VALUES (10,1,'draft','ai','First','Goal','human','owner',1),
                    (10,2,'draft','ai','Revised','Goal','human','owner',2),
                    (20,1,'draft','ai','Unset executor','Goal','human','owner',3);
         INSERT INTO revision_models VALUES
             (10,1,'execution','codex','worker','high'),
             (10,1,'review','codex','old-review',NULL),
             (10,2,'execution','claude','sonnet',NULL),
             (10,2,'validation','codex','old-validation',NULL),
             (20,1,'remediation','codex','old-remediation',NULL);",
    )?;
    let interrupted: &str = Box::leak(
        format!(
            "{}\nCREATE TRIGGER lose_executor AFTER INSERT ON revision_models
         BEGIN DELETE FROM revision_models WHERE task_id=NEW.task_id; END;",
            ALL[0].sql
        )
        .into_boxed_str(),
    );
    let result = apply(
        &mut db,
        &[Migration {
            name: ALL[0].name,
            sql: interrupted,
        }],
    );
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("retained rows changed in revision_models")
    );
    assert_eq!(count(&db, "revision_models"), 5);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        old,
    );
    drop(db);

    for _ in 0..2 {
        let store = Database::open_in(scratch.path())?;
        let db = store.connection();
        assert_eq!(count(db, "tasks"), 2);
        assert_eq!(count(db, "task_revisions"), 3);
        assert_eq!(count(db, "schema_migrations"), 1);
        let mut query = db.prepare(
            "SELECT task_id, revision, role, provider, model, effort FROM revision_models
             ORDER BY task_id, revision",
        )?;
        let rows = query
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        assert_eq!(
            rows,
            [
                (
                    10_i64,
                    1_i64,
                    "execution".into(),
                    "codex".into(),
                    "worker".into(),
                    Some("high".into())
                ),
                (
                    10,
                    2,
                    "execution".into(),
                    "claude".into(),
                    "sonnet".into(),
                    None
                ),
            ]
        );
    }
    Ok(())
}

#[test]
fn v1_reconciliation_rejects_silent_row_loss_and_rolls_back() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('kept', x'2f776f726b', 1)",
        [],
    )?;
    let changed = Box::leak(
        format!(
            "{}\nCREATE TRIGGER discard_copied_project AFTER INSERT ON projects \
             BEGIN DELETE FROM projects WHERE id = NEW.id; END;",
            with_project_column("description TEXT")
        )
        .into_boxed_str(),
    );
    let edited = [Migration {
        name: ALL[0].name,
        sql: changed,
    }];
    let message = apply(db, &edited).unwrap_err().to_string();
    assert!(
        message.contains("retained rows changed in projects"),
        "{message}"
    );
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        ALL[0].sql
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name = 'discard_copied_project'",
            [],
            |row| row.get::<_, i64>(0)
        )?,
        0
    );
    Ok(())
}

#[test]
fn v1_retirement_rolls_back_and_can_retry() -> Result {
    let retired = include_str!("../../tests/fixtures/retired_agent_tables.sql");
    let old: &str = Box::leak(format!("{}\n{retired}", ALL[0].sql).into_boxed_str());
    let db = &mut Connection::open_in_memory()?;
    apply(
        db,
        &[Migration {
            name: ALL[0].name,
            sql: old,
        }],
    )?;
    db.execute_batch(
        "INSERT INTO projects(name, root_path, created_at_ms) VALUES ('kept', x'2f776f726b', 1);
         INSERT INTO project_investigation_limits(project_id,row_version,time_limit_ms,cost_limit_microusd)
             VALUES (1,1,10000,10000);",
    )?;
    let incompatible =
        Box::leak(with_project_column("required_new TEXT NOT NULL").into_boxed_str());
    let error = apply(
        db,
        &[Migration {
            name: ALL[0].name,
            sql: incompatible,
        }],
    )
    .unwrap_err();
    assert!(error.to_string().contains("required_new"), "{error}");
    assert_eq!(count(db, "project_investigation_limits"), 1);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        old
    );

    apply(db, ALL)?;
    assert!(
        db.prepare("SELECT * FROM project_investigation_limits")
            .is_err()
    );
    assert_eq!(count(db, "projects"), 1);
    Ok(())
}

#[test]
fn v1_keeps_every_message_when_kinds_requests_and_promotion_are_removed() -> Result {
    let retired = include_str!("../../tests/fixtures/retired_discussion.sql");
    let old: &str = Box::leak(format!("{}\n{retired}", ALL[0].sql).into_boxed_str());
    let db = &mut Connection::open_in_memory()?;
    apply(
        db,
        &[Migration {
            name: ALL[0].name,
            sql: old,
        }],
    )?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(
        "INSERT INTO projects(name,root_path,created_at_ms) VALUES ('kept',x'2f776f726b',1);
         INSERT INTO tasks(id,project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms)
             VALUES (1,1,'8','new','human',1,1);
         INSERT INTO task_revisions(task_id,revision,lifecycle,kind,title,goal,created_by_kind,created_by,created_at_ms)
             VALUES (1,1,'draft','ai','Task','Goal','ai','test',1);
         INSERT INTO attempts(id,project_id,task_id,revision,number,state,execution_token,started_at_ms,conversation_sealed)
             VALUES (1,1,1,1,1,'running','token',1,1);
         INSERT INTO attempt_steps(attempt_id,project_id,task_id,revision,ordinal,role,state,
             command,working_directory,timeout_ms,started_at_ms,finished_at_ms)
             VALUES (1,1,1,1,1,'check','succeeded','true','.',1000,1,2);
         INSERT INTO discussion_topics(id,task_id,title) VALUES (1,1,'Design');
         INSERT INTO discussion_messages(id,task_id,topic_id,revision,author_kind,author,body,kind,created_at_ms)
             VALUES (1,1,1,1,'human','owner','Which path?','question',1);
         INSERT INTO discussion_requests(id,project_id,task_id,topic_id,revision,source_message,mode,state)
             VALUES (1,1,1,1,1,1,'discuss','queued');
         INSERT INTO discussion_messages(id,task_id,topic_id,revision,author_kind,author,body,kind,reply_to,created_at_ms,planner_request)
             VALUES (2,1,1,1,'ai','planner codex/x','The cache.','answer',1,2,1);
         INSERT INTO discussion_topics(id,task_id,title,origin_message) VALUES (2,1,'Promoted',2);
         INSERT INTO discussion_reads(task_id,seen_message_id) VALUES (1,2);
         INSERT INTO owner_interventions(task_id,action,actor,occurred_at_ms) VALUES (1,'promote','owner',1);",
    )?;

    apply(db, ALL)?;
    let rows = db
        .prepare(
            "SELECT t.title || ' | ' || coalesce(m.author_kind || ' ' || m.author || ': ' || m.body, '-')
             FROM discussion_topics t LEFT JOIN discussion_messages m ON m.topic_id=t.id
             ORDER BY t.id,m.id",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        [
            "Design | human owner: Which path?",
            "Design | ai planner codex/x: The cache.",
            "Promoted | -",
        ]
    );
    for table in [
        "attempts",
        "attempt_steps",
        "discussion_reads",
        "owner_interventions",
    ] {
        assert_eq!(count(db, table), 1, "{table}");
    }
    assert!(db.prepare("SELECT * FROM discussion_requests").is_err());
    assert!(db.prepare("SELECT kind FROM discussion_messages").is_err());
    // Reopening the upgraded database changes nothing.
    apply(db, ALL)?;
    assert_eq!(count(db, "discussion_messages"), 2);
    Ok(())
}

#[test]
fn v1_turns_owner_questions_and_declines_into_discussion_messages() -> Result {
    let waits = "wait_reason IN ('rate_limit', 'provider_unavailable')),";
    assert_eq!(ALL[0].sql.matches(waits).count(), 1);
    let old: &str = Box::leak(
        format!(
            "{}\n{}",
            ALL[0].sql.replace(
                waits,
                "wait_reason IN ('question', 'rate_limit', 'provider_unavailable', 'dependency')),",
            ),
            include_str!("../../tests/fixtures/retired_questions.sql")
        )
        .into_boxed_str(),
    );
    let db = &mut Connection::open_in_memory()?;
    apply(
        db,
        &[Migration {
            name: ALL[0].name,
            sql: old,
        }],
    )?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(
        "INSERT INTO projects(name,root_path,created_at_ms) VALUES ('kept',x'2f776f726b',1);
         INSERT INTO tasks(id,project_id,order_key,lifecycle,origin,created_at_ms,updated_at_ms)
             VALUES (1,1,'8','ready','human',1,1);
         INSERT INTO task_revisions(task_id,revision,lifecycle,kind,title,goal,created_by_kind,created_by,created_at_ms,decided_at_ms,decided_by_kind,decided_by)
             VALUES (1,1,'ready','ai','Task','Goal','human','owner',1,1,'human','owner');
         INSERT INTO attempts(id,project_id,task_id,revision,number,state,wait_reason,waiting_since_ms,execution_token,started_at_ms)
             VALUES (1,1,1,1,1,'waiting','question',3,'token',1);
         INSERT INTO questions(attempt_id,prompt,state,answer,answered_by,created_at_ms,resolved_at_ms)
             VALUES (1,'Which path?','answered','The cache','owner',1,2);
         INSERT INTO questions(attempt_id,prompt,state,created_at_ms) VALUES (1,'Which size?','open',3);
         INSERT INTO owner_interventions(task_id,action,actor,occurred_at_ms) VALUES (1,'answer','owner',2);
         INSERT INTO task_requirements(project_id,task_id,kind,item,scope,stage,reproduction,requested_by_kind,requested_by,state,necessity,created_at_ms,decline_reason,declined_by_kind,declined_by)
             VALUES (1,1,'executable','rg','task','execution','rg: not found','ai','worker','satisfied','dismissed',4,'Use grep','human','owner');",
    )?;

    apply(db, ALL)?;
    let rows = db
        .prepare(
            "SELECT t.title || ' | ' || m.author_kind || ' ' || m.author || ': ' || m.body
             FROM discussion_topics t JOIN discussion_messages m ON m.topic_id=t.id
             ORDER BY m.id",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(
        rows,
        [
            "Owner questions | ai ktask: Which path?",
            "Owner questions | human owner: The cache",
            "Owner questions | ai ktask: Which size?",
            "Declined dependencies | human owner: Declined executable rg: Use grep",
        ]
    );
    let attempt: (String, Option<String>, String) =
        db.query_row("SELECT state,wait_reason,report FROM attempts", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    assert_eq!(
        attempt,
        (
            "paused".into(),
            None,
            crate::application::session::RETIRED_WAIT.into()
        )
    );
    assert_eq!(count(db, "task_requirements"), 1);
    assert!(db.prepare("SELECT * FROM questions").is_err());
    // Reopening the upgraded database changes nothing.
    apply(db, ALL)?;
    assert_eq!(count(db, "discussion_messages"), 4);
    Ok(())
}

#[test]
fn v1_reconciliation_refuses_real_values_that_cast_to_the_same_blob() -> Result {
    let mut db = Connection::open_in_memory()?;
    let old: &'static str = Box::leak(
        format!(
            "{}\nCREATE TABLE real_samples(value REAL) STRICT;",
            ALL[0].sql
        )
        .into_boxed_str(),
    );
    let old_migration = [Migration {
        name: ALL[0].name,
        sql: old,
    }];
    apply(&mut db, &old_migration)?;
    let first = 0.0_f64;
    let second = -0.0_f64;
    assert_ne!(first.to_bits(), second.to_bits());
    let first_blob: String =
        db.query_row("SELECT hex(CAST(?1 AS BLOB))", [first], |row| row.get(0))?;
    let second_blob: String =
        db.query_row("SELECT hex(CAST(?1 AS BLOB))", [second], |row| row.get(0))?;
    assert_eq!(
        first_blob, second_blob,
        "the former check would miss this change"
    );
    db.execute(
        "INSERT INTO real_samples(value) VALUES (?1), (?2)",
        (first, second),
    )?;

    let edited = Box::leak(
        old.replace(
            "CREATE TABLE real_samples(value REAL) STRICT;",
            "CREATE TABLE real_samples(value REAL, note TEXT) STRICT;",
        )
        .into_boxed_str(),
    );
    let new_migration = [Migration {
        name: ALL[0].name,
        sql: edited,
    }];
    let message = apply(&mut db, &new_migration).unwrap_err().to_string();
    assert!(message.contains("REAL values in real_samples"), "{message}");
    assert!(message.contains("database left unchanged"), "{message}");
    assert_eq!(count(&db, "real_samples"), 2);
    assert_eq!(
        db.query_row("SELECT sql FROM schema_migrations", [], |row| row
            .get::<_, String>(0))?,
        old
    );
    assert!(
        db.query_row(
            "SELECT sql FROM sqlite_schema WHERE name = 'real_samples'",
            [],
            |row| row.get::<_, String>(0)
        )?
        .contains("(value REAL)")
    );
    Ok(())
}

#[test]
fn interrupted_first_migration_leaves_an_empty_retryable_database() -> Result {
    let scratch = sandbox()?;
    let mut db = Connection::open(scratch.path().join("ktask.sqlite3"))?;
    db.pragma_update(None, "foreign_keys", true)?;
    let broken = [Migration {
        name: "0001_invalid",
        sql: "CREATE TABLE partial(id INTEGER) STRICT; INVALID SQL;",
    }];
    assert!(apply(&mut db, &broken).is_err());
    assert_eq!(
        db.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))?,
        0
    );
    assert!(db.prepare("SELECT * FROM partial").is_err());
    assert!(db.prepare("SELECT * FROM schema_migrations").is_err());
    drop(db);
    let reopened = Database::open_in(scratch.path())?;
    assert_eq!(count(reopened.connection(), "schema_migrations"), 1);
    Ok(())
}

#[test]
fn table_rebuild_keeps_referenced_data_and_invalid_rebuild_rolls_back() -> Result {
    let scratch = sandbox()?;
    let mut store = Database::open_in(scratch.path())?;
    let db = store.connection_mut();
    db.execute_batch(
        "BEGIN;
         INSERT INTO projects(id, name, root_path, created_at_ms) VALUES (1, 'Keep project', x'2f776f726b', 100);
         INSERT INTO tasks(id, project_id, order_key, lifecycle, origin, created_at_ms, updated_at_ms)
             VALUES (1, 1, '8', 'new', 'human', 100, 100);
         INSERT INTO task_revisions(task_id, revision, lifecycle, kind, title, goal, created_by_kind, created_by, created_at_ms)
             VALUES (1, 1, 'draft', 'ai', 'Keep task', 'Keep goal', 'ai', 'test', 100);
         INSERT INTO acceptance_criteria VALUES (1, 1, 1, 'Keep check');
         COMMIT;",
    )?;
    let rebuild = Migration {
        name: "0002_test_rebuild",
        sql: "CREATE TABLE projects_new (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
                root_path BLOB NOT NULL UNIQUE CHECK (length(root_path) > 0),
                created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
                agent_network INTEGER NOT NULL DEFAULT 0 CHECK (agent_network IN (0, 1)),
                archived_at_ms INTEGER CHECK (archived_at_ms >= created_at_ms)
              ) STRICT;
              INSERT INTO projects_new(id, name, root_path, created_at_ms, agent_network)
                  SELECT id, name, root_path, created_at_ms, agent_network FROM projects;
              DROP TABLE projects;
              ALTER TABLE projects_new RENAME TO projects;",
    };
    let mut migrations = vec![
        Migration {
            name: ALL[0].name,
            sql: ALL[0].sql,
        },
        rebuild,
    ];
    apply(db, &migrations)?;
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(count(db, "queue_tasks"), 1);
    assert!(db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?);
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    migrations.push(Migration {
        name: "0003_invalid_data",
        sql: "DELETE FROM projects;",
    });
    assert!(
        apply(db, &migrations)
            .unwrap_err()
            .to_string()
            .contains("foreign-key violations")
    );
    assert_eq!(count(db, "projects"), 1);
    assert_eq!(count(db, "schema_migrations"), 2);
    assert!(db.pragma_query_value(None, "foreign_keys", |r| r.get::<_, bool>(0))?);
    assert!(db.execute("DELETE FROM projects", []).is_err());
    Ok(())
}

#[test]
fn v1_accepts_sqlite_quoted_table_declaration_but_rejects_changed_constraints() -> Result {
    for changed_constraint in [false, true] {
        let scratch = sandbox()?;
        let recorded = ALL[0].sql.replace(
            "CREATE INDEX ix_revisions_ready ON task_revisions(task_id, lifecycle, revision DESC);\n",
            "",
        );
        assert_ne!(
            recorded, ALL[0].sql,
            "legacy schema must omit ix_revisions_ready"
        );
        let mut live = recorded.replace(
            "CREATE TABLE task_revisions (",
            "CREATE TABLE \"task_revisions\" (",
        );
        assert_ne!(live, recorded, "live schema must quote task_revisions");
        if changed_constraint {
            live = live.replace("CHECK (revision > 0)", "CHECK (revision > 1)");
        }
        let mut db = Connection::open(scratch.path().join("ktask.sqlite3"))?;
        apply(
            &mut db,
            &[Migration {
                name: ALL[0].name,
                sql: Box::leak(live.into_boxed_str()),
            }],
        )?;
        // The original ledger is unquoted; SQLite's rebuilt table declaration is quoted.
        db.execute("UPDATE schema_migrations SET sql = ?1", [&recorded])?;
        db.execute("INSERT INTO projects(name, root_path, created_at_ms) VALUES ('retained', x'2f776f726b', 1)", [])?;
        let result = apply(&mut db, ALL);
        if changed_constraint {
            assert!(
                result
                    .unwrap_err()
                    .to_string()
                    .contains("live schema does not match")
            );
            assert_eq!(
                db.query_row("SELECT sql FROM schema_migrations", [], |r| r
                    .get::<_, String>(0))?,
                recorded
            );
        } else {
            result?;
            assert_eq!(
                db.query_row("SELECT sql FROM schema_migrations", [], |r| r
                    .get::<_, String>(0))?,
                ALL[0].sql
            );
            assert!(
                db.prepare("SELECT 1 FROM sqlite_schema WHERE name='ix_revisions_ready'")?
                    .exists([])?
            );
        }
        assert_eq!(count(&db, "projects"), 1);
        assert_eq!(
            db.query_row("SELECT name FROM projects", [], |r| r.get::<_, String>(0))?,
            "retained"
        );
    }
    Ok(())
}

/// The V1 schema with a column appended to `projects`, independent of its last column.
fn with_project_column(column: &str) -> String {
    const START: &str = "CREATE TABLE projects (\n";
    const END: &str = "\n) STRICT;";
    let (before, projects) = ALL[0]
        .sql
        .split_once(START)
        .expect("projects table declaration");
    let (columns, after) = projects.split_once(END).expect("end of projects table");
    format!("{before}{START}{columns},\n    {column}{END}{after}")
}
