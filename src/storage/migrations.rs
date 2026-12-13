use rusqlite::{Connection, Transaction, TransactionBehavior, params};

use super::{Error, Result};

pub(super) const APPLICATION_ID: i64 = 0x4b54_534b; // KTSK

#[derive(Clone, Copy)]
pub(super) struct Migration {
    pub name: &'static str,
    pub sql: &'static str,
}

pub(super) const ALL: &[Migration] = &[Migration {
    name: "0001_relational_state",
    sql: include_str!("../../migrations/0001_relational_state.sql"),
}];

pub(super) fn current(connection: &Connection, migrations: &[Migration]) -> Result<bool> {
    let identity: i64 = connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if identity != APPLICATION_ID {
        return Ok(false);
    }
    let applied = recorded(connection)?;
    Ok(applied.len() == migrations.len()
        && applied.iter().zip(migrations).enumerate().all(
            |(index, ((version, name, sql), expected))| {
                *version == index as i64 + 1 && name == expected.name && sql == expected.sql
            },
        ))
}

fn recorded(connection: &Connection) -> Result<Vec<(i64, String, String)>> {
    let mut query =
        connection.prepare("SELECT version, name, sql FROM schema_migrations ORDER BY version")?;
    Ok(query
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?)
}

pub(super) fn apply(connection: &mut Connection, migrations: &[Migration]) -> Result<()> {
    if !connection.is_autocommit() {
        return Err(Error::Incompatible(
            "migrations require their own transaction".into(),
        ));
    }
    // SQLite's table-rebuild procedure requires this outside the transaction. All new
    // data is checked before commit, and normal enforcement is restored on both paths.
    let foreign_keys: bool =
        connection.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    connection.pragma_update(None, "foreign_keys", false)?;
    let result = apply_transaction(connection, migrations);
    let restored = connection.pragma_update(None, "foreign_keys", foreign_keys);
    result.and(restored.map_err(Error::from))
}

fn apply_transaction(connection: &mut Connection, migrations: &[Migration]) -> Result<()> {
    // Serializes concurrent openers, including first launch; errors roll back the whole batch.
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let identity: i64 = transaction.pragma_query_value(None, "application_id", |row| row.get(0))?;
    if identity == 0 {
        let objects: i64 = transaction.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*'",
            [],
            |row| row.get(0),
        )?;
        if objects != 0 {
            return Err(Error::Incompatible(
                "unrecognized, nonempty SQLite file".into(),
            ));
        }
        transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
        transaction.execute_batch(
            "CREATE TABLE schema_migrations (
                version INTEGER PRIMARY KEY CHECK (version > 0),
                name TEXT NOT NULL UNIQUE,
                sql TEXT NOT NULL,
                applied_at_ms INTEGER NOT NULL CHECK (applied_at_ms >= 0)
            ) STRICT;",
        )?;
    } else if identity != APPLICATION_ID {
        return Err(Error::Incompatible(
            "file belongs to another application".into(),
        ));
    }

    let applied = recorded(&transaction)?;
    for (index, (version, name, sql)) in applied.iter().enumerate() {
        let expected = migrations
            .get(index)
            .ok_or_else(|| Error::Incompatible("newer schema; use a newer ktask binary".into()))?;
        if *version != index as i64 + 1 || name != expected.name {
            return Err(Error::Incompatible(format!(
                "schema {version} is unrecognized; database left unchanged. Use the binary that created it or restore a compatible backup"
            )));
        }
        if sql != expected.sql {
            if index != 0 {
                return Err(Error::Incompatible(format!(
                    "schema {version} differs from this binary; database left unchanged. Use the binary that created it or restore a compatible backup"
                )));
            }
            reconcile_v1(&transaction, sql, expected.sql).map_err(|error| {
                Error::Incompatible(format!(
                    "cannot reconcile schema {version}: {error}; database left unchanged. Use the previous binary or restore a backup after adjusting the V1 schema"
                ))
            })?;
            transaction.execute(
                "UPDATE schema_migrations SET sql = ?1 WHERE version = 1",
                [expected.sql],
            )?;
        }
    }
    for (index, migration) in migrations.iter().enumerate().skip(applied.len()) {
        transaction.execute_batch(migration.sql)?;
        transaction.execute(
            "INSERT INTO schema_migrations(version, name, sql, applied_at_ms)
             VALUES (?1, ?2, ?3, CAST(unixepoch('subsec') * 1000 AS INTEGER))",
            params![index as i64 + 1, migration.name, migration.sql],
        )?;
    }
    // Check upgraded data, not every row of potentially large histories at every CLI open.
    if applied.len() < migrations.len()
        && transaction
            .prepare("PRAGMA foreign_key_check")?
            .exists([])?
    {
        return Err(Error::Incompatible(
            "foreign-key violations; no changes applied".into(),
        ));
    }
    transaction.commit()?;
    Ok(())
}

type Object = (String, String, String);

// The only tables and columns an edit of V1 may drop: the retired owner-started tools,
// single-task run mode, the discussion's planner requests, message kinds and promotion, and
// the separate owner questions and dependency declines, kept as discussion messages.
const RETIRED_TABLES: &[&str] = &[
    "discussion_requests",
    "agent_fix_steps",
    "agent_fix_changes",
    "agent_fix_probes",
    "agent_fixes",
    "investigation_progress",
    "investigation_references",
    "investigation_fix_steps",
    "investigations",
    "project_investigation_limits",
    "questions",
];
const RETIRED_COLUMNS: &[(&str, &str)] = &[
    ("execution_sessions", "mode"),
    ("discussion_topics", "origin_message"),
    ("discussion_messages", "kind"),
    ("discussion_messages", "reply_to"),
    ("discussion_messages", "planner_request"),
    ("attempts", "conversation_sealed"),
    ("attempt_steps", "discussion_context"),
    ("task_requirements", "decline_reason"),
    ("task_requirements", "declined_by_kind"),
    ("task_requirements", "declined_by"),
];
const MODEL_TABLES: &[&str] = &["default_models", "model_profile_roles", "project_models"];

fn schema_objects(connection: &Connection) -> rusqlite::Result<Vec<Object>> {
    let mut statement = connection.prepare(
        "SELECT type, name, sql FROM sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' AND name <> 'schema_migrations'
         ORDER BY type, name",
    )?;
    statement
        .query_map([], |row| {
            let kind: String = row.get(0)?;
            let name: String = row.get(1)?;
            let mut sql: String = row.get(2)?;
            // SQLite can quote the table name when rewriting CREATE TABLE.
            // Normalize only that declaration; constraints, literals and all
            // other schema text must still match the recorded definition.
            if kind == "table" {
                let prefix = format!("CREATE TABLE {name}");
                if let Some(tail) = sql.strip_prefix(&prefix)
                    && tail.starts_with(|c: char| c.is_whitespace() || c == '(')
                {
                    sql = format!("CREATE TABLE {}{tail}", quote(&name));
                }
            }
            Ok((kind, name, sql))
        })?
        .collect()
}

fn tables(connection: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut statement = connection.prepare(
        "SELECT name FROM sqlite_schema
         WHERE type = 'table' AND name NOT GLOB 'sqlite_*' AND name <> 'schema_migrations'
         ORDER BY name",
    )?;
    statement.query_map([], |row| row.get(0))?.collect()
}

fn columns(connection: &Connection, table: &str) -> rusqlite::Result<Vec<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA table_xinfo({})", quote(table)))?;
    statement
        .query_map([], |row| {
            let hidden: i64 = row.get(6)?;
            Ok((row.get::<_, String>(1)?, hidden))
        })?
        .filter_map(|row| match row {
            Ok((name, 0)) => Some(Ok(name)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

fn same_rows(
    transaction: &Transaction<'_>,
    table: &str,
    backup: &str,
    names: &[String],
) -> Result<bool> {
    // CAST(REAL AS BLOB) first formats a decimal string, so distinct floats can
    // become identical. Refuse those rows until they can be compared exactly.
    let real_columns = names
        .iter()
        .map(|name| format!("typeof({}) = 'real'", quote(name)))
        .collect::<Vec<_>>()
        .join(" OR ");
    for source in [
        format!("temp.{}", quote(backup)),
        format!("main.{}", quote(table)),
    ] {
        let real_row = format!("SELECT 1 FROM {source} WHERE {real_columns} LIMIT 1");
        if transaction.prepare(&real_row)?.exists([])? {
            return Err(Error::Incompatible(format!(
                "REAL values in {table} cannot be compared exactly"
            )));
        }
    }
    // Compare stored type and bytes as well as multiplicity. SQLite can coerce a
    // value when a retained column's affinity changes, and triggers can silently
    // remove copied rows while leaving both integrity checks green.
    let values = names
        .iter()
        .map(|name| {
            let name = quote(name);
            format!("typeof({name}), hex(CAST({name} AS BLOB))")
        })
        .collect::<Vec<_>>()
        .join(", ");
    let groups = (1..=names.len() * 2)
        .map(|position| position.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let old = format!(
        "SELECT {values}, count(*) FROM temp.{} GROUP BY {groups}",
        quote(backup)
    );
    let new = format!(
        "SELECT {values}, count(*) FROM main.{} GROUP BY {groups}",
        quote(table)
    );
    for (left, right) in [(&old, &new), (&new, &old)] {
        let differences = format!("SELECT 1 FROM ({left} EXCEPT {right}) LIMIT 1");
        if transaction.prepare(&differences)?.exists([])? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Reads what the retired owner channels hold while their table and columns still exist,
/// and pauses an attempt that waited on the owner: resuming it asks again through the
/// discussion. Runs while no view or trigger exists.
fn collect_owner_channels(transaction: &Transaction<'_>, declines: bool) -> Result<()> {
    transaction.execute_batch(
        "CREATE TEMP TABLE ktask_v1_owner_messages(
             task INTEGER, revision INTEGER, topic TEXT, kind TEXT, author TEXT, body TEXT,
             at INTEGER, source INTEGER, part INTEGER, answer INTEGER);
         INSERT INTO ktask_v1_owner_messages
             SELECT a.task_id,a.revision,'Owner questions','ai','ktask',q.prompt,
                    q.created_at_ms,q.id,0,0
             FROM questions q JOIN attempts a ON a.id=q.attempt_id;
         INSERT INTO ktask_v1_owner_messages
             SELECT a.task_id,a.revision,'Owner questions','ai',q.answered_by,q.answer,
                    q.resolved_at_ms,q.id,1,1
             FROM questions q JOIN attempts a ON a.id=q.attempt_id WHERE q.state='answered';",
    )?;
    if declines {
        transaction.execute_batch(
            "INSERT INTO ktask_v1_owner_messages
                 SELECT q.task_id,
                        coalesce((SELECT revision FROM attempts WHERE id=q.attempt_id),
                                 (SELECT max(revision) FROM task_revisions WHERE task_id=q.task_id)),
                        'Declined dependencies',
                        CASE q.declined_by_kind WHEN 'human' THEN 'human' ELSE 'ai' END,
                        q.declined_by,
                        'Declined ' || q.kind || ' ' || q.item || ': ' || q.decline_reason,
                        q.created_at_ms,q.id,2,0
                 FROM task_requirements q WHERE q.decline_reason IS NOT NULL;",
        )?;
    }
    transaction.execute(
        "UPDATE attempts SET state='paused',report=?1,wait_reason=NULL,waiting_since_ms=NULL,
             resume_at_ms=NULL
         WHERE state='waiting' AND wait_reason IN ('question','dependency')",
        [crate::application::session::RETIRED_WAIT],
    )?;
    Ok(())
}

/// The collected questions, answers and declines become ordinary discussion messages. An
/// answer is the owner's only where a human action recorded it.
fn restore_owner_messages(transaction: &Transaction<'_>) -> Result<()> {
    transaction.execute_batch(
        "INSERT INTO discussion_topics(task_id,title)
             SELECT DISTINCT task,topic FROM ktask_v1_owner_messages ORDER BY task,topic;
         INSERT INTO discussion_messages(task_id,topic_id,revision,author_kind,author,body,created_at_ms)
             SELECT m.task,
                    (SELECT max(id) FROM discussion_topics WHERE task_id=m.task AND title=m.topic),
                    m.revision,
                    CASE WHEN m.answer=1 AND EXISTS(SELECT 1 FROM owner_interventions i
                             WHERE i.task_id=m.task AND i.action='answer' AND i.actor=m.author)
                         THEN 'human' ELSE m.kind END,
                    m.author,m.body,m.at
             FROM ktask_v1_owner_messages m ORDER BY m.at,m.source,m.part;
         DROP TABLE temp.ktask_v1_owner_messages;",
    )?;
    Ok(())
}

/// Translate an unfinished single-task run inside the schema transaction. The existing
/// completion receipt, if any, already limits admission and needs no second marker.
fn restore_session_intent(transaction: &Transaction<'_>, backup: &str) -> Result<()> {
    let invalid =
        format!("SELECT 1 FROM temp.{backup} WHERE mode IS NULL OR mode NOT IN ('queue','one')");
    if transaction.prepare(&invalid)?.exists([])? {
        return Err(Error::Incompatible(
            "unrecognized execution session mode".into(),
        ));
    }
    let retired = crate::application::session::RETIRED_WAIT;
    transaction.execute_batch(&format!(
        "UPDATE execution_sessions AS s
         SET state='waiting', reason='Intervention resolved; waiting for supervisor handoff'
         WHERE s.project_id IN (SELECT project_id FROM temp.{backup} WHERE mode='one')
           AND s.state='stopped' AND s.reason='Intervention resolved; Run one awaits explicit Run or Resume'
           AND (s.stopped_after_task IS NULL OR s.completion_continuation_task IS NOT NULL)
           AND EXISTS (
               SELECT 1 FROM current_tasks t JOIN attempts a ON a.id=t.latest_attempt_id
               WHERE t.project_id=s.project_id AND a.report='{retired}'
           );
         UPDATE tasks SET stop_after_completion=1
         WHERE id IN (
             SELECT t.id FROM current_tasks t
             JOIN execution_sessions s ON s.project_id=t.project_id
             JOIN temp.{backup} old ON old.project_id=s.project_id AND old.mode='one'
             WHERE s.stopped_after_task IS NULL
               AND (s.state IN ('running','waiting','resume_requested','paused')
                    OR (s.state='stopped' AND t.status='failed'))
         );
         UPDATE execution_sessions
         SET observer_enabled=1
         WHERE project_id IN (SELECT project_id FROM temp.{backup} WHERE mode='one')
           AND (stopped_after_task IS NULL OR completion_continuation_task IS NOT NULL)
           AND state IN ('running','waiting','resume_requested');
         UPDATE execution_sessions
         SET reason=CASE reason
             WHEN 'Run one completed the current task' THEN 'Run stopped'
             WHEN 'Intervention resolved; Run one awaits explicit Run or Resume' THEN 'Intervention resolved; use Run or Resume'
             WHEN 'Intervention resolved; continuing task' THEN 'Intervention resolved; continuing queue'
             ELSE reason END
         WHERE project_id IN (SELECT project_id FROM temp.{backup} WHERE mode='one');"
    ))?;
    Ok(())
}

fn reconcile_v1(transaction: &Transaction<'_>, recorded: &str, desired: &str) -> Result<()> {
    let recorded_schema = Connection::open_in_memory()?;
    recorded_schema.execute_batch(recorded)?;
    if schema_objects(transaction)? != schema_objects(&recorded_schema)? {
        return Err(Error::Incompatible(
            "live schema does not match its recorded V1 definition".into(),
        ));
    }
    let desired_schema = Connection::open_in_memory()?;
    desired_schema.execute_batch(desired)?;
    if schema_objects(&recorded_schema)? == schema_objects(&desired_schema)? {
        return Ok(());
    }

    let old_tables = tables(&recorded_schema)?;
    let new_tables = tables(&desired_schema)?;
    let session_columns = |schema| columns(schema, "execution_sessions");
    let remove_session_mode = session_columns(&recorded_schema)?
        .iter()
        .any(|name| name == "mode")
        && !session_columns(&desired_schema)?
            .iter()
            .any(|name| name == "mode");
    for table in &old_tables {
        if !new_tables.contains(table) {
            if RETIRED_TABLES.contains(&table.as_str()) {
                continue;
            }
            return Err(Error::Incompatible(format!("table {table} was removed")));
        }
        for column in columns(&recorded_schema, table)? {
            if !columns(&desired_schema, table)?.contains(&column)
                && !RETIRED_COLUMNS.contains(&(table.as_str(), column.as_str()))
            {
                return Err(Error::Incompatible(format!(
                    "column {table}.{column} was removed"
                )));
            }
        }
    }

    // Only tables whose definition changed are copied and compared: an unchanged table,
    // such as hundreds of megabytes of output, stays in place.
    let recorded_objects = schema_objects(&recorded_schema)?;
    let desired_objects = schema_objects(&desired_schema)?;
    let table_definition = |objects: &[Object], table: &str| {
        objects
            .iter()
            .find(|(kind, name, _)| kind == "table" && name == table)
            .cloned()
    };
    let changed: Vec<&String> = old_tables
        .iter()
        .filter(|table| new_tables.contains(table))
        .filter(|table| {
            table_definition(&recorded_objects, table) != table_definition(&desired_objects, table)
        })
        .collect();
    let sequences = {
        let mut statement = transaction.prepare("SELECT name, seq FROM sqlite_sequence")?;
        statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    // Views and triggers can name any table; they are cheap to recreate.
    for (kind, name, sql) in &recorded_objects {
        let kept = desired_objects.contains(&(kind.clone(), name.clone(), sql.clone()));
        if kind == "view" || kind == "trigger" || (kind == "index" && !kept) {
            transaction.execute_batch(&format!("DROP {} IF EXISTS {}", kind, quote(name)))?;
        }
    }
    let retiring_questions = old_tables.iter().any(|table| table == "questions")
        && !new_tables.iter().any(|table| table == "questions");
    if retiring_questions {
        let declines = columns(&recorded_schema, "task_requirements")?
            .iter()
            .any(|name| name == "decline_reason");
        collect_owner_channels(transaction, declines)?;
    }
    for table in RETIRED_TABLES {
        if old_tables.iter().any(|old| old == table) && !new_tables.iter().any(|new| new == table) {
            transaction.execute_batch(&format!("DROP TABLE {}", quote(table)))?;
        }
    }
    for (index, table) in changed.iter().enumerate() {
        // Oversight now comes from project defaults. Compare all retained executor
        // rows exactly as for every other rebuilt table.
        let retained = if table.as_str() == "revision_models" {
            " WHERE role = 'execution'"
        } else if MODEL_TABLES.contains(&table.as_str())
            && table_definition(&recorded_objects, table)
                .is_some_and(|(_, _, sql)| sql.contains("'operator'"))
            && table_definition(&desired_objects, table)
                .is_some_and(|(_, _, sql)| !sql.contains("'operator'"))
        {
            " WHERE role <> 'operator'"
        } else {
            ""
        };
        transaction.execute_batch(&format!(
            "CREATE TEMP TABLE {} AS SELECT * FROM main.{}{retained}",
            quote(&format!("ktask_v1_backup_{index}")),
            quote(table)
        ))?;
        transaction.execute_batch(&format!("DROP TABLE {}", quote(table)))?;
    }
    // Create, in script order, every desired object the database now lacks.
    for sql in missing_objects(transaction, &desired_schema)? {
        transaction.execute_batch(&sql)?;
    }
    let mut legacy_sessions = None;
    for (index, table) in changed.iter().enumerate() {
        let mut names = columns(&recorded_schema, table)?;
        let kept = columns(&desired_schema, table)?;
        names.retain(|name| kept.contains(name));
        let retired_mode = remove_session_mode && table.as_str() == "execution_sessions";
        let list = names
            .iter()
            .map(|name| quote(name))
            .collect::<Vec<_>>()
            .join(", ");
        let backup = format!("ktask_v1_backup_{index}");
        transaction.execute_batch(&format!(
            "INSERT INTO main.{} ({list}) SELECT {list} FROM temp.{}",
            quote(table),
            quote(&backup)
        ))?;
        if !same_rows(transaction, table, &backup, &names)? {
            return Err(Error::Incompatible(format!(
                "retained rows changed in {table}"
            )));
        }
        let backup = quote(&backup);
        if retired_mode {
            legacy_sessions = Some(backup);
        } else {
            transaction.execute_batch(&format!("DROP TABLE temp.{backup}"))?;
        }
    }
    if retiring_questions {
        restore_owner_messages(transaction)?;
    }
    if let Some(backup) = legacy_sessions {
        // The tasks table may have needed reconciliation too.
        restore_session_intent(transaction, &backup)?;
        transaction.execute_batch(&format!("DROP TABLE temp.{backup}"))?;
    }
    let old_rounds = columns(&recorded_schema, "repair_rounds")?;
    if !old_rounds.iter().any(|column| column == "timeout_reason")
        && columns(&desired_schema, "repair_rounds")?
            .iter()
            .any(|column| column == "timeout_reason")
    {
        crate::application::repair_round::recover_timeout_reasons(transaction)?;
        crate::application::repair_round::recover_baseline_timeout_rounds(transaction)?;
    }
    for (name, sequence) in sequences {
        transaction.execute(
            "UPDATE sqlite_sequence SET seq = max(seq, ?2) WHERE name = ?1",
            params![name, sequence],
        )?;
    }
    if new_tables
        .iter()
        .any(|table| table == "launch_storage_pauses")
        && !old_tables
            .iter()
            .any(|table| table == "launch_storage_pauses")
    {
        crate::application::retention::recover_legacy_storage_waits(transaction)?;
    }
    if schema_objects(transaction)? != desired_objects {
        return Err(Error::Incompatible(
            "reconciled schema differs from the V1 definition".into(),
        ));
    }
    if transaction
        .prepare("PRAGMA foreign_key_check")?
        .exists([])?
    {
        return Err(Error::Incompatible("foreign-key violations".into()));
    }
    for table in tables(&desired_schema)?
        .iter()
        .filter(|table| changed.contains(table) || !old_tables.contains(table))
    {
        let integrity: String = transaction.query_row(
            &format!("PRAGMA integrity_check({})", quote(table)),
            [],
            |row| row.get(0),
        )?;
        if integrity != "ok" {
            return Err(Error::Incompatible(format!(
                "integrity check of {table}: {integrity}"
            )));
        }
    }
    Ok(())
}

/// The SQL of each object in `desired`, in script order, that `live` lacks or defines differently.
fn missing_objects(live: &Connection, desired: &Connection) -> Result<Vec<String>> {
    let present = schema_objects(live)?;
    let mut statement = desired.prepare(
        "SELECT type, name FROM sqlite_schema
         WHERE name NOT GLOB 'sqlite_*' AND name <> 'schema_migrations' ORDER BY rowid",
    )?;
    let order = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let wanted = schema_objects(desired)?;
    Ok(order
        .into_iter()
        .filter_map(|(kind, name)| {
            wanted
                .iter()
                .find(|(k, n, _)| *k == kind && *n == name)
                .filter(|object| !present.contains(object))
                .map(|(_, _, sql)| format!("{sql};"))
        })
        .collect())
}

#[cfg(test)]
#[path = "migration_tests.rs"]
mod tests;
