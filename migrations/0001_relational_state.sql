-- Unreleased V1 schema. Edit this definition in place until the first release.
-- No historical data conversions or compatibility-only fields.

-- Named role/model/effort mappings shared by every project in the instance. A profile only
-- maps roles to models the existing provider adapters run; it never names a new provider.
CREATE TABLE model_profiles (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE COLLATE NOCASE CHECK (length(trim(name)) > 0 AND length(name) <= 64),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;

CREATE TABLE model_profile_roles (
    profile_id INTEGER NOT NULL REFERENCES model_profiles(id),
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'operator')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    PRIMARY KEY (profile_id, role)
) STRICT;

CREATE TABLE projects (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE CHECK (length(trim(name)) > 0),
    root_path BLOB NOT NULL UNIQUE CHECK (length(root_path) > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    -- A task starts only after the project checks pass on its clean starting commit.
    check_before_task INTEGER NOT NULL DEFAULT 1 CHECK (check_before_task IN (0, 1)),
    -- Writable agent turns may use the network (offline mode requires provider enforcement).
    agent_network INTEGER NOT NULL DEFAULT 1 CHECK (agent_network IN (0, 1)),
    -- An explicit local opt-in for a project-owned shell command. NULL leaves caches alone.
    cache_maintenance_command TEXT CHECK (length(trim(cache_maintenance_command)) > 0),
    cache_maintenance_timeout_ms INTEGER NOT NULL DEFAULT 10000 CHECK (cache_maintenance_timeout_ms > 0),
    cache_maintenance_version INTEGER NOT NULL DEFAULT 0 CHECK (cache_maintenance_version >= 0),
    -- Retained for V1 reconciliation; ignored by execution.
    initial_continuation TEXT NOT NULL DEFAULT 'queue' CHECK (initial_continuation IN ('single', 'queue')),
    initial_planner_approval TEXT NOT NULL DEFAULT 'automatic' CHECK (initial_planner_approval IN ('automatic', 'review_required')),
    -- The model profile this project inherits from; NULL inherits the user defaults alone.
    -- A profile a project selects cannot be deleted.
    profile_id INTEGER REFERENCES model_profiles(id),
    transcript_recovery_cursor INTEGER NOT NULL DEFAULT 0 CHECK (transcript_recovery_cursor >= 0)
) STRICT;

-- Retained, no longer used: ktask manages no tools or provisioning. These five tables and
-- the columns attempt_progress.verified_environment, attempt_steps.environment_fingerprint
-- and resource_breaches.repair_environment stay only because V1 reconciliation refuses a
-- removed table or column.
CREATE TABLE tool_generations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    version TEXT NOT NULL CHECK (length(trim(version)) > 0),
    platform TEXT NOT NULL CHECK (length(trim(platform)) > 0),
    architecture TEXT NOT NULL CHECK (length(trim(architecture)) > 0),
    components_json TEXT NOT NULL CHECK (json_valid(components_json)),
    path BLOB NOT NULL UNIQUE CHECK (length(path) > 0),
    provenance TEXT NOT NULL CHECK (provenance IN ('external', 'managed')),
    observed_signature TEXT NOT NULL,
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE project_tools (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL,
    generation_id INTEGER NOT NULL REFERENCES tool_generations(id),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    PRIMARY KEY(project_id, name)
) STRICT;

CREATE TABLE project_tool_epochs (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    epoch INTEGER NOT NULL CHECK (epoch > 0)
) STRICT;

CREATE TABLE provision_policy (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    enabled INTEGER NOT NULL DEFAULT 0 CHECK (enabled IN (0,1)),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0)
) STRICT;

CREATE TABLE provision_consents (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    recipe TEXT NOT NULL,
    source_id INTEGER NOT NULL REFERENCES tool_generations(id),
    license_sha256 TEXT NOT NULL CHECK (length(license_sha256) = 64),
    bootstrap_sha256 TEXT NOT NULL CHECK (length(bootstrap_sha256) = 64),
    actor_kind TEXT NOT NULL CHECK (actor_kind = 'human'),
    actor_name TEXT NOT NULL,
    accepted_at_ms INTEGER NOT NULL,
    PRIMARY KEY(project_id, recipe, source_id)
) STRICT;

-- Project delivery is guarded independently of task and preference versions.
CREATE TABLE project_delivery (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version >= 0),
    mode TEXT NOT NULL DEFAULT 'direct' CHECK (mode IN ('local', 'direct', 'pr')),
    remote TEXT NOT NULL DEFAULT 'origin',
    base_branch TEXT NOT NULL DEFAULT '',
    branch TEXT CHECK (length(trim(branch)) > 0),
    owned_tip TEXT CHECK (length(owned_tip) IN (40,64))
) STRICT;

-- Execution intent is project scoped and survives terminals and interventions.
-- Attempt state remains solely on attempts; this records the scheduler's policy.
CREATE TABLE execution_sessions (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    generation INTEGER NOT NULL DEFAULT 1 CHECK (generation > 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'waiting', 'resume_requested', 'paused', 'stopped', 'completed')),
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0),
    observer_enabled INTEGER CHECK (observer_enabled IN (0,1)),
    stopped_after_task INTEGER REFERENCES tasks(id),
    completion_continuation_task INTEGER REFERENCES tasks(id),
    observer_key TEXT,
    observer_claimed_at_ms INTEGER CHECK (observer_claimed_at_ms >= 0),
    observer_retry_at_ms INTEGER CHECK (observer_retry_at_ms >= 0),
    observer_diagnosis_key TEXT,
    observer_plan TEXT,
    observer_repair_key TEXT CHECK (observer_repair_key IS NULL OR length(observer_repair_key) = 64),
    observer_repair_before_workflow INTEGER CHECK (observer_repair_before_workflow IN (0,1)),
    observer_plan_task INTEGER,
    observer_plan_revision INTEGER
) STRICT;

-- A launch reserve wait can precede the first attempt. Tie it to the task
-- and the session generation that encountered it.
CREATE TABLE launch_storage_pauses (
    project_id INTEGER PRIMARY KEY REFERENCES execution_sessions(project_id),
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    generation INTEGER NOT NULL,
    used_bytes INTEGER NOT NULL,
    used_files INTEGER NOT NULL,
    max_bytes INTEGER NOT NULL,
    max_files INTEGER NOT NULL
) STRICT;

-- A control request belongs to the runner's lease, not to the issuing terminal.
CREATE TABLE pending_controls (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    action TEXT NOT NULL CHECK (action IN ('stop', 'done')),
    reason TEXT NOT NULL,
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('human', 'ai')),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    state TEXT NOT NULL CHECK (state IN ('requested', 'completed')),
    stash TEXT,
    stash_checked INTEGER NOT NULL DEFAULT 0 CHECK (stash_checked IN (0, 1)),
    completed_version INTEGER
) STRICT;

-- This project's own model overrides, the layer above its profile. A missing role inherits the
-- selected profile, then the user defaults. Resolved values are copied into revision_models,
-- never followed through a mutable reference.
CREATE TABLE project_models (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'operator')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    PRIMARY KEY (project_id, role)
) STRICT;

-- Work categories: how to execute, review, validate and remediate a kind of work. A row with a
-- NULL project_id is user scope (every project of the instance); a row with a project_id
-- overrides the user scope and the built-in code, documents and art categories of that
-- project by name. Resolved values are copied into revision_categories, never followed.
CREATE TABLE work_categories (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER REFERENCES projects(id),
    name TEXT NOT NULL COLLATE NOCASE CHECK (length(trim(name)) > 0 AND length(name) <= 64),
    description TEXT NOT NULL DEFAULT '',
    -- Whether the project's checks gate this work: a baseline check and a check step.
    run_checks INTEGER NOT NULL CHECK (run_checks IN (0, 1)),
    execution_template TEXT NOT NULL CHECK (length(trim(execution_template)) > 0),
    review_template TEXT NOT NULL CHECK (length(trim(review_template)) > 0),
    validation_template TEXT NOT NULL CHECK (length(trim(validation_template)) > 0),
    remediation_template TEXT NOT NULL CHECK (length(trim(remediation_template)) > 0),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;
CREATE UNIQUE INDEX ux_work_categories_user ON work_categories(name) WHERE project_id IS NULL;
CREATE UNIQUE INDEX ux_work_categories_project ON work_categories(project_id, name) WHERE project_id IS NOT NULL;

-- Review lenses: named specialist review instructions (concurrency, security, simplicity or the
-- user's own). A row with a NULL project_id is user scope; a row with a project_id overrides the
-- user scope and the built-in lenses of that project by name. Selected lenses are copied into
-- revision_lenses, never followed through a mutable reference.
CREATE TABLE review_lenses (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER REFERENCES projects(id),
    name TEXT NOT NULL COLLATE NOCASE CHECK (length(trim(name)) > 0 AND length(name) <= 64),
    description TEXT NOT NULL DEFAULT '',
    instructions TEXT NOT NULL CHECK (length(trim(instructions)) > 0),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= 0)
) STRICT;
CREATE UNIQUE INDEX ux_review_lenses_user ON review_lenses(name) WHERE project_id IS NULL;
CREATE UNIQUE INDEX ux_review_lenses_project ON review_lenses(project_id, name) WHERE project_id IS NOT NULL;

-- The ordered lenses a project's new tasks select unless a task chooses its own. Absent rows mean
-- the ordinary single review. Names are resolved when a revision is defined, not here.
CREATE TABLE project_lens_defaults (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    lens TEXT NOT NULL COLLATE NOCASE CHECK (length(trim(lens)) > 0),
    PRIMARY KEY (project_id, ordinal),
    UNIQUE (project_id, lens)
) STRICT;

-- The user-wide model defaults, the lowest layer every project inherits.
CREATE TABLE default_models (
    role TEXT PRIMARY KEY CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'operator')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0)
) STRICT;

-- Reusable settings a newly registered project starts with (one row, versioned). Never a
-- command, path, remote or branch: those belong to each project.
CREATE TABLE user_defaults (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    row_version INTEGER NOT NULL CHECK (row_version > 0),
    agent_network INTEGER NOT NULL CHECK (agent_network IN (0, 1)),
    check_before_task INTEGER NOT NULL CHECK (check_before_task IN (0, 1)),
    check_timeout_ms INTEGER NOT NULL CHECK (check_timeout_ms > 0),
    -- Retained for V1 reconciliation; ignored by execution.
    continuation TEXT NOT NULL DEFAULT 'queue' CHECK (continuation IN ('single', 'queue')),
    planner_approval TEXT NOT NULL CHECK (planner_approval IN ('automatic', 'review_required')),
    delivery_mode TEXT NOT NULL CHECK (delivery_mode IN ('local', 'direct', 'pr')),
    -- A saved model set may explicitly clear roles that have factory defaults.
    models_configured INTEGER NOT NULL DEFAULT 0 CHECK (models_configured IN (0, 1)),
    -- The profile a newly registered project selects.
    default_profile_id INTEGER REFERENCES model_profiles(id)
) STRICT;

-- Commands are executed by the supervisor, never inferred from a model's claim.
CREATE TABLE project_checks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    command TEXT NOT NULL CHECK (length(trim(command)) > 0),
    working_directory TEXT NOT NULL CHECK (length(working_directory) > 0),
    timeout_ms INTEGER NOT NULL CHECK (timeout_ms > 0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    quick INTEGER NOT NULL DEFAULT 0 CHECK (quick IN (0, 1)),
    report_required INTEGER NOT NULL DEFAULT 0 CHECK (report_required IN (0, 1)),
    UNIQUE (project_id, name),
    UNIQUE (id, project_id)
) STRICT;

CREATE TABLE tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    stop_after_completion INTEGER NOT NULL DEFAULT 0 CHECK (stop_after_completion IN (0,1)),
    project_id INTEGER NOT NULL REFERENCES projects(id),
    order_key TEXT COLLATE BINARY NOT NULL CHECK (length(order_key) > 0
        AND order_key NOT GLOB '*[^0-9a-f]*' AND substr(order_key, -1) <> '0'),
    lifecycle TEXT NOT NULL CHECK (lifecycle IN ('new', 'ready', 'blocked', 'succeeded', 'succeeded_override', 'failed_skipped', 'superseded', 'cancelled', 'deleted')),
    origin TEXT NOT NULL CHECK (origin IN ('human', 'planner', 'remediator', 'import', 'worker')),
    origin_task_id INTEGER REFERENCES tasks(id),
    origin_attempt_id INTEGER,
    recovery_root_id INTEGER REFERENCES tasks(id),
    automatic_replans INTEGER NOT NULL DEFAULT 0 CHECK (automatic_replans BETWEEN 0 AND 10),
    -- Set by Stop and by a decided revision: the next Run starts fresh, not from the last attempt.
    reset_pending INTEGER NOT NULL DEFAULT 0 CHECK (reset_pending IN (0, 1)),
    reset_worktree TEXT,
    -- Run and Retry restart the limits: only attempts numbered above this one count.
    counted_from INTEGER NOT NULL DEFAULT 0 CHECK (counted_from >= 0),
    row_version INTEGER NOT NULL DEFAULT 1 CHECK (row_version > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= created_at_ms),
    closed_at_ms INTEGER CHECK (closed_at_ms >= created_at_ms AND (closed_at_ms IS NULL OR stop_after_completion = 0)),
    resolution_reason TEXT,
    resolved_by_kind TEXT CHECK (resolved_by_kind IN ('human', 'ai', 'system')),
    resolved_by TEXT,
    UNIQUE (id, project_id),
    UNIQUE (project_id, order_key),
    FOREIGN KEY (origin_attempt_id, origin_task_id) REFERENCES attempts(id, task_id),
    CHECK ((origin = 'worker' AND origin_task_id IS NOT NULL AND origin_attempt_id IS NOT NULL)
        OR (origin <> 'worker' AND origin_task_id IS NULL AND origin_attempt_id IS NULL)),
    CHECK ((lifecycle IN ('new', 'ready', 'blocked') AND closed_at_ms IS NULL)
        OR (lifecycle IN ('succeeded', 'succeeded_override', 'failed_skipped', 'superseded', 'cancelled', 'deleted') AND closed_at_ms IS NOT NULL)),
    CHECK (lifecycle NOT IN ('succeeded_override', 'failed_skipped') OR
        (resolution_reason IS NOT NULL AND length(trim(resolution_reason)) > 0
         AND resolved_by_kind IS NOT NULL AND resolved_by IS NOT NULL AND length(trim(resolved_by)) > 0)),
    CHECK ((resolved_by_kind IS NULL AND resolved_by IS NULL) OR
        (resolved_by_kind IS NOT NULL AND resolved_by IS NOT NULL AND length(trim(resolved_by)) > 0))
) STRICT;

CREATE TABLE task_lifecycle_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    action TEXT NOT NULL CHECK (action IN ('closed', 'reopened')),
    outcome TEXT CHECK (outcome IN ('succeeded', 'succeeded_override', 'failed_skipped', 'superseded', 'cancelled')),
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('human', 'ai', 'system')),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    occurred_at_ms INTEGER NOT NULL CHECK (occurred_at_ms >= 0),
    CHECK ((action = 'closed') = (outcome IS NOT NULL))
) STRICT;
CREATE INDEX ix_task_lifecycle_events_task ON task_lifecycle_events(task_id, id);

-- No selected-revision pointer/circular FK. Latest ready revision is derived; attempts pin inputs.
CREATE TABLE task_revisions (
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    revision INTEGER NOT NULL CHECK (revision > 0),
    lifecycle TEXT NOT NULL CHECK (lifecycle IN ('draft', 'ready', 'rejected', 'retired')),
    kind TEXT NOT NULL CHECK (kind IN ('ai', 'human', 'docs')),
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    goal TEXT NOT NULL CHECK (length(trim(goal)) > 0),
    change_reason TEXT,
    created_by_kind TEXT NOT NULL CHECK (created_by_kind IN ('human', 'ai', 'system')),
    created_by TEXT NOT NULL CHECK (length(trim(created_by)) > 0),
    attempt_limit INTEGER CHECK (attempt_limit > 0),
    attempt_timeout_ms INTEGER CHECK (attempt_timeout_ms > 0),
    stage_timeout_ms INTEGER CHECK (stage_timeout_ms > 0),
    check_runs INTEGER NOT NULL DEFAULT 1 CHECK (check_runs > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    decided_at_ms INTEGER CHECK (decided_at_ms >= created_at_ms),
    decided_by_kind TEXT CHECK (decided_by_kind IN ('human', 'ai', 'system')),
    decided_by TEXT,
    PRIMARY KEY (task_id, revision),
    CHECK ((lifecycle = 'draft' AND decided_at_ms IS NULL AND decided_by_kind IS NULL AND decided_by IS NULL)
        OR (lifecycle <> 'draft' AND decided_at_ms IS NOT NULL AND decided_by_kind IS NOT NULL
            AND decided_by IS NOT NULL AND length(trim(decided_by)) > 0))
) STRICT;

-- A preparation belongs to the resulting draft revision. The owner still decides
-- whether to approve it or reject it, including when it was merged into another task.
CREATE TABLE draft_preparations (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('revise', 'merge', 'propose_rejection')),
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    merge_task_id INTEGER REFERENCES tasks(id),
    planner TEXT NOT NULL CHECK (length(trim(planner)) > 0),
    PRIMARY KEY (task_id, revision),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision) ON DELETE CASCADE,
    CHECK ((decision = 'merge') = (merge_task_id IS NOT NULL)),
    CHECK (merge_task_id <> task_id)
) STRICT;

-- A promoted topic links to the original message; the source topic keeps its transcript.
CREATE TABLE discussion_topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    origin_message INTEGER,
    UNIQUE (task_id, id),
    UNIQUE (task_id, origin_message),
    FOREIGN KEY (task_id, origin_message) REFERENCES discussion_messages(task_id, id)
) STRICT;
CREATE INDEX ix_discussion_topics_task ON discussion_topics(task_id, id);

CREATE TABLE discussion_messages (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL,
    topic_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('human','ai')),
    author TEXT NOT NULL CHECK (length(trim(author)) > 0),
    body TEXT NOT NULL CHECK (length(trim(body)) > 0),
    kind TEXT NOT NULL CHECK (kind IN ('comment','question','answer','proposal','decision','constraint','hint','critique')),
    reply_to INTEGER,
    created_at_ms INTEGER NOT NULL,
    planner_request INTEGER REFERENCES discussion_requests(id),
    UNIQUE (task_id, id),
    FOREIGN KEY (task_id, topic_id) REFERENCES discussion_topics(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (task_id, reply_to) REFERENCES discussion_messages(task_id, id),
    CHECK (kind <> 'answer' OR reply_to IS NOT NULL)
) STRICT;
CREATE INDEX ix_discussion_messages_topic ON discussion_messages(topic_id, id);
CREATE INDEX ix_discussion_replies ON discussion_messages(reply_to) WHERE reply_to IS NOT NULL;
CREATE INDEX ix_discussion_planner_messages ON discussion_messages(planner_request) WHERE planner_request IS NOT NULL;
CREATE INDEX ix_discussion_ai_messages ON discussion_messages(task_id, id) WHERE author_kind = 'ai';

-- The owner's latest seen AI message for each task. An absent row means nothing was seen.
CREATE TABLE discussion_reads (
    task_id INTEGER PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    seen_message_id INTEGER NOT NULL CHECK (seen_message_id > 0)
) STRICT;

CREATE TABLE discussion_requests (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    topic_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    source_message INTEGER NOT NULL,
    mode TEXT NOT NULL CHECK (mode IN ('discuss','challenge')),
    attempt_id INTEGER,
    deferred_attempt_id INTEGER,
    state TEXT NOT NULL DEFAULT 'queued' CHECK (state IN ('queued','ready','failed')),
    brief TEXT,
    executor_input TEXT,
    error TEXT,
    offered_step INTEGER REFERENCES attempt_steps(id),
    delivered_at_ms INTEGER,
    FOREIGN KEY (task_id, topic_id) REFERENCES discussion_topics(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (task_id, source_message) REFERENCES discussion_messages(task_id, id),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, project_id, task_id, revision) REFERENCES attempts(id, project_id, task_id, revision),
    FOREIGN KEY (deferred_attempt_id, project_id, task_id, revision) REFERENCES attempts(id, project_id, task_id, revision),
    UNIQUE (source_message),
    CHECK (deferred_attempt_id IS NULL OR attempt_id IS NULL),
    CHECK (executor_input IS NULL OR (attempt_id IS NOT NULL AND state = 'ready')),
    CHECK (delivered_at_ms IS NULL OR (offered_step IS NOT NULL AND (executor_input IS NOT NULL OR state='failed')))
) STRICT;
CREATE INDEX ix_discussion_planning ON discussion_requests(project_id, id) WHERE state='queued';
CREATE INDEX ix_discussion_relay ON discussion_requests(attempt_id, id)
    WHERE delivered_at_ms IS NULL;
CREATE INDEX ix_discussion_offered ON discussion_requests(offered_step) WHERE offered_step IS NOT NULL;

-- Project-owned guidance. The generated catalog key travels with local source
-- references, so equal task/message numbers in different instances cannot alias.
CREATE TABLE knowledge_catalogs (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    origin TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    interval_ms INTEGER NOT NULL CHECK (interval_ms >= 0),
    due_at_ms INTEGER NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    last_error TEXT
) STRICT;

CREATE TABLE knowledge_entries (
    project_id INTEGER NOT NULL REFERENCES knowledge_catalogs(project_id) ON DELETE CASCADE,
    id TEXT NOT NULL,
    origin_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    origin_project TEXT NOT NULL,
    author_kind TEXT NOT NULL CHECK (author_kind IN ('human','ai')),
    author TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('decision','fix')),
    topic TEXT NOT NULL,
    title TEXT NOT NULL,
    applicability TEXT NOT NULL,
    version_scope TEXT NOT NULL,
    environment_scope TEXT NOT NULL,
    guidance TEXT NOT NULL,
    reusable_because TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('proposed','active','conflicted','archived')),
    created_at_ms INTEGER NOT NULL,
    reviewed_at_ms INTEGER,
    source_checked_at_ms INTEGER,
    source_withheld INTEGER NOT NULL DEFAULT 0 CHECK (source_withheld IN (0,1)),
    reason TEXT NOT NULL,
    PRIMARY KEY (project_id,id)
) STRICT;
CREATE INDEX ix_knowledge_topic ON knowledge_entries(project_id,topic,status);

-- Only an explicit owner decision creates a publication. Its wording, evidence
-- and provenance stay on the originating entry.
CREATE TABLE knowledge_publications (
    project_id INTEGER NOT NULL,
    entry_id TEXT NOT NULL PRIMARY KEY,
    status TEXT NOT NULL CHECK (status IN ('active','conflicted','withdrawn')),
    role TEXT NOT NULL CHECK (role IN ('any','execution','review','validation','remediation','planning')),
    category TEXT NOT NULL,
    keywords TEXT NOT NULL,
    reason TEXT NOT NULL,
    FOREIGN KEY (project_id,entry_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE
) STRICT;

CREATE TABLE knowledge_publication_exceptions (
    entry_id TEXT NOT NULL REFERENCES knowledge_publications(entry_id) ON DELETE CASCADE,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    PRIMARY KEY (entry_id,project_id)
) STRICT;

CREATE TABLE knowledge_sources (
    project_id INTEGER NOT NULL,
    entry_id TEXT NOT NULL,
    origin TEXT NOT NULL,
    origin_project TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('file','commit','discussion')),
    locator TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    supports_guidance INTEGER NOT NULL DEFAULT 0 CHECK (supports_guidance IN (0,1)),
    FOREIGN KEY (project_id,entry_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE,
    PRIMARY KEY (project_id,entry_id,origin,kind,locator,fingerprint)
) STRICT;

CREATE TABLE knowledge_conflicts (
    project_id INTEGER NOT NULL,
    first_id TEXT NOT NULL,
    second_id TEXT NOT NULL CHECK (first_id < second_id),
    reason TEXT NOT NULL,
    FOREIGN KEY (project_id,first_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE,
    FOREIGN KEY (project_id,second_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE,
    PRIMARY KEY (project_id,first_id,second_id)
) STRICT;
CREATE INDEX ix_knowledge_conflict_second ON knowledge_conflicts(project_id,second_id);

CREATE TABLE knowledge_history (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    entry_id TEXT NOT NULL,
    occurred_at_ms INTEGER NOT NULL,
    actor_kind TEXT NOT NULL CHECK (actor_kind IN ('human','ai')),
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    reason TEXT NOT NULL,
    related_id TEXT,
    previous_wording_digest TEXT,
    FOREIGN KEY (project_id,entry_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE
) STRICT;
CREATE INDEX ix_knowledge_history_entry ON knowledge_history(project_id,entry_id,seq);

CREATE TABLE knowledge_imports (
    project_id INTEGER NOT NULL REFERENCES knowledge_catalogs(project_id) ON DELETE CASCADE,
    entry_digest TEXT NOT NULL,
    entry_id TEXT NOT NULL,
    FOREIGN KEY (project_id,entry_id) REFERENCES knowledge_entries(project_id,id) ON DELETE CASCADE,
    PRIMARY KEY (project_id,entry_digest)
) STRICT;

CREATE TABLE revision_models (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('execution', 'review', 'validation', 'remediation')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    PRIMARY KEY (task_id, revision, role),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision)
) STRICT;

-- A category exactly as a revision pinned it: name, where it came from, whether checks gate the
-- work and the four role templates. Revisions share a snapshot while the category is unchanged,
-- so a long queue stores each distinct set of templates once. Snapshots are never changed.
CREATE TABLE category_snapshots (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    digest TEXT NOT NULL UNIQUE CHECK (length(digest) = 64),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    scope TEXT NOT NULL CHECK (scope IN ('built_in', 'user', 'project')),
    run_checks INTEGER NOT NULL CHECK (run_checks IN (0, 1)),
    execution_template TEXT NOT NULL CHECK (length(trim(execution_template)) > 0),
    review_template TEXT NOT NULL CHECK (length(trim(review_template)) > 0),
    validation_template TEXT NOT NULL CHECK (length(trim(validation_template)) > 0),
    remediation_template TEXT NOT NULL CHECK (length(trim(remediation_template)) > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0)
) STRICT;

-- The category snapshot a revision was defined with. Later edits of the category never reach the
-- revision. A revision without a row (defined before categories existed, or Human work) runs the
-- built-in category of its kind, or none.
CREATE TABLE revision_categories (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    snapshot_id INTEGER NOT NULL REFERENCES category_snapshots(id),
    PRIMARY KEY (task_id, revision),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision)
) WITHOUT ROWID, STRICT;

-- The ordered lenses a revision pinned, with the instructions they had when it was defined. No
-- rows means the ordinary single review. Later edits of review_lenses never reach the revision.
CREATE TABLE revision_lenses (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    scope TEXT NOT NULL CHECK (scope IN ('built_in', 'user', 'project')),
    instructions TEXT NOT NULL CHECK (length(trim(instructions)) > 0),
    PRIMARY KEY (task_id, revision, ordinal),
    UNIQUE (task_id, revision, name),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision)
) WITHOUT ROWID, STRICT;

CREATE TABLE acceptance_criteria (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    description TEXT NOT NULL CHECK (length(trim(description)) > 0),
    PRIMARY KEY (task_id, revision, ordinal),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision)
) STRICT;

-- Provenance/dependencies between normal tasks, not a second population of proposed tasks.
CREATE TABLE task_links (
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    related_task_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('repairs', 'replaces', 'depends_on', 'derived_from')),
    PRIMARY KEY (task_id, related_task_id, kind),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (related_task_id, project_id) REFERENCES tasks(id, project_id),
    CHECK (task_id <> related_task_id)
) STRICT;

-- Owner and system prerequisites can wait before an attempt begins. A live worker claim
-- needs an independent necessity decision. The probe records whether setup is available.
CREATE TABLE task_requirements (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    attempt_id INTEGER,
    kind TEXT NOT NULL CHECK (kind IN ('executable', 'sdk_component', 'capability', 'registered_tool')),
    item TEXT NOT NULL CHECK (length(trim(item)) BETWEEN 1 AND 160),
    required_version TEXT CHECK (length(trim(required_version)) BETWEEN 1 AND 80),
    version_bound TEXT NOT NULL DEFAULT 'minimum' CHECK (version_bound IN ('minimum', 'exact', 'maximum')),
    -- Old declarations retain their version even when no reason was recorded.
    version_reason TEXT CHECK (length(trim(version_reason)) BETWEEN 1 AND 240),
    version_dropped INTEGER NOT NULL DEFAULT 0 CHECK (version_dropped IN (0, 1)),
    scope TEXT NOT NULL CHECK (scope IN ('task', 'project', 'host')),
    stage TEXT NOT NULL CHECK (stage IN ('baseline', 'execution', 'check', 'review', 'validation')),
    reproduction TEXT NOT NULL CHECK (length(trim(reproduction)) BETWEEN 1 AND 1024),
    requested_by_kind TEXT NOT NULL CHECK (requested_by_kind IN ('human', 'ai', 'system')),
    requested_by TEXT NOT NULL CHECK (length(trim(requested_by)) > 0),
    state TEXT NOT NULL CHECK (state IN ('unverified', 'waiting', 'satisfied')),
    observed TEXT,
    checked_at_ms INTEGER,
    necessity TEXT CHECK (necessity IN ('confirmed', 'dismissed')),
    necessity_reason TEXT,
    install_tree TEXT,
    decline_reason TEXT CHECK (length(trim(decline_reason)) BETWEEN 1 AND 2048),
    declined_by_kind TEXT CHECK (declined_by_kind IN ('human', 'ai', 'system')),
    declined_by TEXT CHECK (length(trim(declined_by)) > 0),
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id),
    CHECK (required_version IS NOT NULL OR (version_bound='minimum' AND version_reason IS NULL AND version_dropped=0)),
    CHECK (version_bound='minimum' OR version_reason IS NOT NULL),
    CHECK ((decline_reason IS NULL AND declined_by_kind IS NULL AND declined_by IS NULL)
        OR (decline_reason IS NOT NULL AND declined_by_kind IS NOT NULL AND declined_by IS NOT NULL
            AND necessity IS 'dismissed' AND state='satisfied'))
) STRICT;
CREATE UNIQUE INDEX ux_task_requirement_identity ON task_requirements(task_id, kind, item, coalesce(required_version,''), version_bound, scope, stage);
CREATE INDEX ix_task_requirements_pending ON task_requirements(task_id, state);

CREATE TABLE attempts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    number INTEGER NOT NULL CHECK (number > 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'paused', 'waiting', 'succeeded', 'failed', 'interrupted', 'cancelled')),
    execution_token TEXT NOT NULL UNIQUE CHECK (length(trim(execution_token)) > 0),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    finished_at_ms INTEGER CHECK (finished_at_ms >= started_at_ms),
    active_ms INTEGER NOT NULL DEFAULT 0 CHECK (active_ms >= 0),
    supervisor_repair_prompt TEXT,
    conversation_sealed INTEGER NOT NULL DEFAULT 0 CHECK (conversation_sealed IN (0,1)),
    rate_waits INTEGER NOT NULL DEFAULT 0 CHECK (rate_waits BETWEEN 0 AND 3),
    wait_reason TEXT CHECK (wait_reason IN ('question', 'rate_limit', 'provider_unavailable', 'dependency')),
    waiting_since_ms INTEGER CHECK (waiting_since_ms >= started_at_ms),
    resume_at_ms INTEGER CHECK (resume_at_ms >= waiting_since_ms),
    outcome TEXT,
    failure_category TEXT CHECK (failure_category IN ('rate_limit', 'timeout', 'transport', 'configuration', 'environment', 'protocol', 'check', 'check_timeout', 'review', 'validation', 'agent', 'interrupted', 'unknown')),
    base_commit TEXT,
    head_commit TEXT,
    report TEXT,
    observer_handoff TEXT CHECK (observer_handoff IN ('retained', 'reconsider', 'reconsider_before_workflow', 'retry_transport', 'final')),
    observer_blocker TEXT CHECK (length(observer_blocker) = 64),
    CHECK ((state = 'waiting' AND wait_reason IS NOT NULL AND waiting_since_ms IS NOT NULL)
        OR (state <> 'waiting' AND wait_reason IS NULL AND waiting_since_ms IS NULL AND resume_at_ms IS NULL)),
    UNIQUE (task_id, number),
    UNIQUE (id, task_id),
    UNIQUE (id, project_id, task_id, revision),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    CHECK ((state IN ('running', 'paused', 'waiting') AND finished_at_ms IS NULL AND outcome IS NULL AND failure_category IS NULL)
        OR (state IN ('succeeded', 'cancelled') AND finished_at_ms IS NOT NULL AND outcome IS NOT NULL AND length(trim(outcome)) > 0 AND failure_category IS NULL)
        OR (state IN ('failed', 'interrupted') AND finished_at_ms IS NOT NULL AND outcome IS NOT NULL AND length(trim(outcome)) > 0 AND failure_category IS NOT NULL))
) STRICT;
CREATE TABLE recovery_repairs (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    repair_key TEXT NOT NULL CHECK (length(repair_key) = 64),
    attempt_id INTEGER NOT NULL,
    PRIMARY KEY (task_id, revision, repair_key),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id)
) STRICT;
-- A running attempt pins delivery policy and records each external boundary.
-- After a crash, the supervisor reads remote state before retrying a push or PR.
CREATE TABLE attempt_delivery (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    mode TEXT NOT NULL CHECK (mode IN ('local', 'direct', 'pr')),
    remote TEXT NOT NULL,
    destination_url TEXT NOT NULL CHECK (mode = 'local' OR length(trim(destination_url)) > 0),
    base_branch TEXT NOT NULL,
    branch TEXT,
    stage TEXT NOT NULL CHECK (stage IN ('preparing', 'work', 'checkpointing', 'checkpointed', 'integrating', 'verified', 'pushed', 'pr_ready')),
    checkpoint_head TEXT CHECK (length(checkpoint_head) IN (40,64)),
    fetched_base TEXT CHECK (length(fetched_base) IN (40,64)),
    pushed_head TEXT CHECK (length(pushed_head) IN (40,64)),
    pr_url TEXT,
    pending_head TEXT,
    pending_tip TEXT,
    handoff_target INTEGER REFERENCES tasks(id),
    handoff_claimed_by INTEGER REFERENCES attempts(id),
    repair_origin_task INTEGER REFERENCES tasks(id),
    sync_cycles INTEGER NOT NULL DEFAULT 0 CHECK (sync_cycles BETWEEN 0 AND 6),
    restart_sync INTEGER NOT NULL DEFAULT 0 CHECK (restart_sync IN (0,1)),
    retargeted INTEGER NOT NULL DEFAULT 0 CHECK (retargeted IN (0,1))
) STRICT;
CREATE UNIQUE INDEX ux_live_attempt_task ON attempts(task_id) WHERE state IN ('running', 'paused', 'waiting');
CREATE UNIQUE INDEX ux_running_attempt_project ON attempts(project_id) WHERE state = 'running';

-- The latest successful read of a PR, shared by attempts delivered to that exact URL.
CREATE TABLE pull_request_observations (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    url TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('OPEN', 'MERGED', 'CLOSED')),
    observed_at_ms INTEGER NOT NULL CHECK (observed_at_ms >= 0),
    PRIMARY KEY (project_id, url)
) STRICT;

-- Normal implementation/review/fix/validation progress survives supervisor restarts.
CREATE TABLE attempt_progress (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    repair_round INTEGER NOT NULL DEFAULT 0 CHECK (repair_round BETWEEN 0 AND 10),
    phase TEXT NOT NULL CHECK (phase IN ('baseline','implement','judge','replanned','fix','integrate','check','review','validate','verify_fix','decide','final_judge','complete')),
    context TEXT NOT NULL DEFAULT '',
    evidence TEXT NOT NULL DEFAULT '',
    verified_tree TEXT NOT NULL DEFAULT '',
    verified_environment TEXT NOT NULL DEFAULT '',
    reset_fresh INTEGER NOT NULL DEFAULT 0 CHECK (reset_fresh IN (0,1)),
    repeat_check_plan TEXT,
    repeat_check_after_step INTEGER NOT NULL DEFAULT 0 CHECK (repeat_check_after_step >= 0),
    -- Supervisor explanations for remediation, delivery and other workflow transitions.
    why TEXT NOT NULL DEFAULT ''
) STRICT;

-- One finished specialist review of one source state in one repair round: which lens, which step ran
-- it and whether it found a critical problem. A resumed attempt reuses the row instead of reviewing
-- the same tree again; a later repair round reviews afresh, whatever the repair left behind.
CREATE TABLE lens_reviews (
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    repair_round INTEGER NOT NULL CHECK (repair_round BETWEEN 0 AND 10),
    source_tree TEXT NOT NULL CHECK (length(source_tree) IN (40,64)),
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    lens TEXT NOT NULL CHECK (length(trim(lens)) > 0),
    step_id INTEGER NOT NULL REFERENCES attempt_steps(id),
    critical INTEGER NOT NULL CHECK (critical IN (0, 1)),
    summary TEXT NOT NULL CHECK (length(trim(summary)) > 0),
    PRIMARY KEY (attempt_id, repair_round, source_tree, ordinal),
    UNIQUE (step_id)
) WITHOUT ROWID, STRICT;

-- The findings of a lens review, attributed through their review row.
CREATE TABLE lens_review_findings (
    attempt_id INTEGER NOT NULL,
    repair_round INTEGER NOT NULL,
    source_tree TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    finding INTEGER NOT NULL CHECK (finding > 0),
    severity TEXT NOT NULL CHECK (severity IN ('critical', 'minor')),
    description TEXT NOT NULL CHECK (length(trim(description)) > 0),
    PRIMARY KEY (attempt_id, repair_round, source_tree, ordinal, finding),
    FOREIGN KEY (attempt_id, repair_round, source_tree, ordinal) REFERENCES lens_reviews(attempt_id, repair_round, source_tree, ordinal)
) WITHOUT ROWID, STRICT;

-- Provider session != worker process != attempt. Waiting may have no process at all.
CREATE TABLE ai_sessions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    task_id INTEGER,
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    provider_scope TEXT NOT NULL CHECK (length(trim(provider_scope)) > 0),
    provider_session_id TEXT CHECK (length(trim(provider_session_id)) > 0),
    state TEXT NOT NULL CHECK (state IN ('open', 'closed', 'unavailable')),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    last_used_at_ms INTEGER NOT NULL CHECK (last_used_at_ms >= created_at_ms),
    UNIQUE (provider, provider_scope, provider_session_id),
    UNIQUE (id, project_id, provider),
    UNIQUE (id, project_id, task_id, role, provider),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id)
) STRICT;

CREATE TABLE attempt_steps (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    role TEXT NOT NULL CHECK (role IN ('execution', 'check', 'review', 'validation', 'remediation')),
    state TEXT NOT NULL CHECK (state IN ('running', 'succeeded', 'changes_requested', 'failed', 'interrupted', 'skipped')),
    session_id INTEGER,
    provider TEXT,
    model TEXT,
    effort TEXT CHECK (length(trim(effort)) > 0),
    invocation TEXT CHECK (invocation IN ('start', 'resume', 'nudge')),
    project_check_id INTEGER,
    check_name TEXT,
    command TEXT,
    working_directory TEXT,
    timeout_ms INTEGER CHECK (timeout_ms > 0),
    source_tree TEXT CHECK (source_tree IS NULL OR length(source_tree) IN (40,64)),
    environment_fingerprint TEXT,
    reused_from_step_id INTEGER REFERENCES attempt_steps(id),
    workflow_phase TEXT,
    workflow_event_id INTEGER,
    repeat_check_after_step INTEGER CHECK (repeat_check_after_step >= 0),
    repeat_check_run INTEGER CHECK (repeat_check_run IS NULL OR
        (repeat_check_run > 0 AND role = 'check' AND reused_from_step_id IS NULL)),
    exit_code INTEGER,
    report_required INTEGER NOT NULL DEFAULT 0 CHECK (report_required = 0 OR (report_required = 1 AND role = 'check')),
    check_report TEXT CHECK (check_report IS NULL OR (role = 'check' AND exit_code IS NOT NULL AND json_valid(check_report))),
    passed_count INTEGER CHECK (passed_count >= 0),
    failed_count INTEGER CHECK (failed_count >= 0),
    ignored_count INTEGER CHECK (ignored_count >= 0),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    finished_at_ms INTEGER CHECK (finished_at_ms >= started_at_ms),
    report TEXT,
    final_question TEXT CHECK (final_question IS NULL OR (role='remediation' AND state='succeeded' AND length(trim(final_question))>0)),
    repair_summary TEXT CHECK (repair_summary IS NULL OR (role='review' AND state='changes_requested')),
    discussion_context TEXT CHECK (discussion_context IS NULL OR
        (role='execution' AND discussion_context IN ('offered','received'))),
    CHECK ((repeat_check_after_step IS NULL) = (repeat_check_run IS NULL)),
    UNIQUE (attempt_id, ordinal),
    UNIQUE (id, project_id, task_id, revision),
    UNIQUE (id, task_id, revision),
    FOREIGN KEY (attempt_id, project_id, task_id, revision) REFERENCES attempts(id, project_id, task_id, revision),
    FOREIGN KEY (session_id, project_id, task_id, role, provider) REFERENCES ai_sessions(id, project_id, task_id, role, provider),
    FOREIGN KEY (project_check_id, project_id) REFERENCES project_checks(id, project_id),
    -- Orphan settlement interrupts work without establishing when it ended.
    CHECK ((state = 'running' AND finished_at_ms IS NULL) OR state = 'interrupted'
        OR (state <> 'running' AND finished_at_ms IS NOT NULL)),
    CHECK ((passed_count IS NULL AND failed_count IS NULL AND ignored_count IS NULL)
        OR (role = 'check' AND passed_count IS NOT NULL AND failed_count IS NOT NULL AND ignored_count IS NOT NULL)),
    CHECK ((role IN ('execution', 'review', 'validation', 'remediation') AND session_id IS NOT NULL
                AND provider IS NOT NULL AND length(trim(provider)) > 0
                AND model IS NOT NULL AND length(trim(model)) > 0
                AND invocation IS NOT NULL
                AND project_check_id IS NULL AND check_name IS NULL AND command IS NULL AND working_directory IS NULL AND timeout_ms IS NULL AND source_tree IS NULL AND reused_from_step_id IS NULL AND exit_code IS NULL)
        OR (role = 'check' AND session_id IS NULL AND provider IS NULL AND model IS NULL AND effort IS NULL AND invocation IS NULL
                AND command IS NOT NULL AND length(trim(command)) > 0 AND working_directory IS NOT NULL AND timeout_ms IS NOT NULL))
) STRICT;

CREATE TABLE check_timeouts (
    step_id INTEGER PRIMARY KEY REFERENCES attempt_steps(id),
    output_start INTEGER NOT NULL CHECK (output_start >= 0),
    output_end INTEGER NOT NULL CHECK (output_end >= output_start),
    decision TEXT CHECK (decision IN ('repair', 'reconsider', 'extend', 'escalate')),
    reason TEXT,
    extension_ms INTEGER CHECK (extension_ms > 0),
    CHECK ((extension_ms IS NOT NULL) = (decision IS 'extend'))
) STRICT;

-- A storage limit that stopped its producer, and the remediation model's decision on it.
CREATE TABLE resource_breaches (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    limit_name TEXT NOT NULL CHECK (limit_name IN ('scratch_bytes', 'scratch_entries', 'artifact_file_bytes', 'artifact_attempt_bytes', 'artifact_attempt_files', 'output_bytes', 'output_rows')),
    configured INTEGER NOT NULL CHECK (configured > 0),
    measured INTEGER NOT NULL CHECK (measured >= 0),
    cause TEXT NOT NULL,
    summary TEXT NOT NULL,
    report TEXT NOT NULL CHECK (length(trim(report)) > 0),
    output_end INTEGER NOT NULL CHECK (output_end >= 0),
    detected_at_ms INTEGER NOT NULL CHECK (detected_at_ms >= 0),
    decision TEXT CHECK (decision IN ('repair', 'extend', 'escalate')),
    reason TEXT CHECK (reason IS NULL OR length(trim(reason)) > 0),
    extended_to INTEGER CHECK (extended_to > configured),
    repair_plan TEXT,
    repair_tree TEXT,
    repair_environment TEXT,
    decided_at_ms INTEGER CHECK (decided_at_ms >= detected_at_ms),
    CHECK ((decision IS NULL) = (reason IS NULL) AND (decision IS NULL) = (decided_at_ms IS NULL)),
    CHECK ((extended_to IS NOT NULL) = (decision IS 'extend'))
) STRICT;
CREATE INDEX resource_breaches_attempt ON resource_breaches(attempt_id, limit_name);

-- Resource limits the owner set. A NULL project is the instance default every project
-- inherits. `extended` is a raise ktask made itself for steady evidence growth; it never
-- raises the owner's ceiling and an owner's value replaces it.
CREATE TABLE resource_limit_settings (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER REFERENCES projects(id),
    limit_name TEXT NOT NULL CHECK (limit_name IN ('scratch_bytes', 'scratch_entries', 'artifact_file_bytes', 'artifact_attempt_bytes', 'artifact_attempt_files', 'output_bytes', 'output_rows', 'runner_log_bytes')),
    value INTEGER CHECK (value > 0),
    extended INTEGER CHECK (extended > 0),
    ceiling INTEGER CHECK (ceiling > 0),
    CHECK (value IS NOT NULL OR extended IS NOT NULL OR ceiling IS NOT NULL),
    CHECK (extended IS NULL OR project_id IS NOT NULL)
) STRICT;
CREATE UNIQUE INDEX ux_resource_limit_settings ON resource_limit_settings(ifnull(project_id, 0), limit_name);

-- The most any successful attempt of a project needed of each limit.
CREATE TABLE resource_high_water (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    limit_name TEXT NOT NULL,
    value INTEGER NOT NULL CHECK (value >= 0),
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    PRIMARY KEY (project_id, limit_name)
) STRICT;

-- The most managed scratch any one worker of an attempt used, as its guardian measured it.
CREATE TABLE attempt_scratch_peaks (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    entries INTEGER NOT NULL CHECK (entries >= 0)
) STRICT;

-- Why a paused attempt is waiting on a limit or the storage budget (storage_max_*). `deterministic` means repeating the same work
-- under the same limit (and, when recorded, the same source) would pause it again.
CREATE TABLE resource_pauses (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    limit_name TEXT NOT NULL,
    value INTEGER NOT NULL CHECK (value > 0),
    measured INTEGER CHECK (measured >= 0),
    deterministic INTEGER NOT NULL CHECK (deterministic IN (0, 1)),
    source_tree TEXT CHECK (source_tree IS NULL OR length(source_tree) IN (40,64)),
    -- What a write the storage budget refused would have added; zero for a limit.
    claim INTEGER NOT NULL DEFAULT 0 CHECK (claim >= 0)
) STRICT;

-- A finished check whose transcript still has to be archived from the retained output. The
-- check's result is already recorded and the check is not run again for it.
CREATE TABLE pending_transcripts (
    step_id INTEGER PRIMARY KEY REFERENCES attempt_steps(id),
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    relative_path TEXT NOT NULL,
    source_tree TEXT NOT NULL CHECK (length(source_tree) IN (40,64)),
    output_start INTEGER NOT NULL CHECK (output_start >= 0),
    output_end INTEGER NOT NULL CHECK (output_end >= output_start),
    reason TEXT,
    output_bytes INTEGER CHECK (output_bytes >= 0),
    sizing_sequence INTEGER CHECK (sizing_sequence > output_start AND sizing_sequence <= output_end),
    sizing_row_bytes INTEGER NOT NULL DEFAULT 0 CHECK (sizing_row_bytes >= 0),
    sizing_bytes INTEGER NOT NULL DEFAULT 0 CHECK (sizing_bytes >= sizing_row_bytes)
) STRICT;

-- One worker's deliberate evidence. While 'collecting', `source_path` holds the files kept
-- apart from its deleted scratch. 'truncated' means some files were not archived; each file
-- is then listed in evidence_manifest.
CREATE TABLE evidence_collections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    relative_prefix TEXT NOT NULL,
    source_path BLOB NOT NULL,
    source_tree TEXT NOT NULL CHECK (length(source_tree) IN (40,64)),
    state TEXT NOT NULL CHECK (state IN ('collecting', 'complete', 'truncated')),
    total_files INTEGER NOT NULL DEFAULT 0 CHECK (total_files >= 0),
    total_bytes INTEGER NOT NULL DEFAULT 0 CHECK (total_bytes >= 0),
    archived_files INTEGER NOT NULL DEFAULT 0 CHECK (archived_files >= 0),
    archived_bytes INTEGER NOT NULL DEFAULT 0 CHECK (archived_bytes >= 0),
    note TEXT
) STRICT;
CREATE INDEX ix_evidence_collections_attempt ON evidence_collections(attempt_id, id);

CREATE TABLE evidence_manifest (
    collection_id INTEGER NOT NULL REFERENCES evidence_collections(id),
    ordinal INTEGER NOT NULL CHECK (ordinal >= 0),
    name TEXT NOT NULL,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    checksum_sha256 TEXT CHECK (checksum_sha256 IS NULL OR length(checksum_sha256) = 64),
    -- NULL when the file was archived, else why it was not.
    omitted TEXT,
    PRIMARY KEY (collection_id, ordinal)
) STRICT;

CREATE TABLE criterion_results (
    step_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    criterion_ordinal INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('running', 'passed', 'needs_work', 'failed', 'skipped')),
    evidence TEXT,
    PRIMARY KEY (step_id, criterion_ordinal),
    FOREIGN KEY (step_id, task_id, revision) REFERENCES attempt_steps(id, task_id, revision),
    FOREIGN KEY (task_id, revision, criterion_ordinal) REFERENCES acceptance_criteria(task_id, revision, ordinal),
    CHECK (state = 'running' OR (evidence IS NOT NULL AND length(trim(evidence)) > 0))
) STRICT;

CREATE TABLE model_calls (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    task_id INTEGER,
    revision INTEGER,
    step_id INTEGER,
    session_id INTEGER,
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    request_key TEXT NOT NULL UNIQUE CHECK (length(trim(request_key)) > 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'succeeded', 'failed', 'interrupted')),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    finished_at_ms INTEGER CHECK (finished_at_ms >= started_at_ms),
    -- Uncached input for EVERY provider. Inclusive reports must be converted before insertion.
    input_tokens INTEGER CHECK (input_tokens >= 0),
    cache_read_tokens INTEGER CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER CHECK (cache_write_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens >= 0),
    cost_microusd INTEGER CHECK (cost_microusd >= 0),
    error TEXT,
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    FOREIGN KEY (step_id, project_id, task_id, revision) REFERENCES attempt_steps(id, project_id, task_id, revision),
    FOREIGN KEY (session_id, project_id, provider) REFERENCES ai_sessions(id, project_id, provider),
    CHECK ((task_id IS NULL AND revision IS NULL AND step_id IS NULL) OR (task_id IS NOT NULL AND revision IS NOT NULL)),
    CHECK ((state = 'running' AND finished_at_ms IS NULL AND error IS NULL)
        OR (state = 'succeeded' AND finished_at_ms IS NOT NULL AND error IS NULL)
        OR (state IN ('failed', 'interrupted') AND error IS NOT NULL AND length(trim(error)) > 0
            AND (finished_at_ms IS NOT NULL OR (state = 'interrupted' AND step_id IS NOT NULL))))
) STRICT;

CREATE TABLE questions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    prompt TEXT NOT NULL CHECK (length(trim(prompt)) > 0),
    state TEXT NOT NULL CHECK (state IN ('open', 'answered', 'cancelled')),
    answer TEXT,
    answered_by TEXT,
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    resolved_at_ms INTEGER CHECK (resolved_at_ms >= created_at_ms),
    CHECK ((state = 'open' AND answer IS NULL AND answered_by IS NULL AND resolved_at_ms IS NULL)
        OR (state = 'answered' AND answer IS NOT NULL AND length(trim(answer)) > 0 AND answered_by IS NOT NULL AND length(trim(answered_by)) > 0 AND resolved_at_ms IS NOT NULL)
        OR (state = 'cancelled' AND answer IS NULL AND answered_by IS NULL AND resolved_at_ms IS NOT NULL))
) STRICT;

CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    task_id INTEGER,
    attempt_id INTEGER,
    occurred_at_ms INTEGER NOT NULL CHECK (occurred_at_ms >= 0),
    kind TEXT NOT NULL CHECK (length(trim(kind)) > 0),
    level TEXT NOT NULL CHECK (level IN ('info', 'warning', 'error')),
    message TEXT NOT NULL CHECK (length(trim(message)) > 0),
    workflow_key TEXT,
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id),
    CHECK (attempt_id IS NULL OR task_id IS NOT NULL)
) STRICT;

-- The phase event identifies a repair even if a replan reuses its displayed round number.
CREATE TABLE repair_rounds (
    event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    round INTEGER NOT NULL CHECK (round BETWEEN 1 AND 10),
    stage TEXT NOT NULL CHECK (stage IN ('verify','validate')),
    check_name TEXT,
    summary TEXT,
    worker_claim TEXT,
    closed INTEGER NOT NULL DEFAULT 0 CHECK (closed IN (0,1)),
    CHECK ((stage='verify') = (check_name IS NOT NULL))
) STRICT;

CREATE TABLE attempt_output (
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    stream TEXT NOT NULL CHECK (stream IN ('stdout', 'stderr', 'system')),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    content TEXT NOT NULL,
    PRIMARY KEY (attempt_id, sequence)
) STRICT;

-- Every attempt has a row: new attempts start at zero; attempts recorded before the
-- counters existed are backfilled from their retained rows when storage opens.
CREATE TABLE attempt_output_usage (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    rows INTEGER NOT NULL CHECK (rows >= 0)
) STRICT;

-- Counters follow every output mutation in the same transaction.
CREATE TRIGGER attempt_output_usage_insert AFTER INSERT ON attempt_output
BEGIN
    UPDATE attempt_output_usage SET
        bytes=bytes+length(CAST(NEW.content AS BLOB)), rows=rows+1
    WHERE attempt_id=NEW.attempt_id;
END;

CREATE TRIGGER attempt_output_usage_delete AFTER DELETE ON attempt_output
BEGIN
    UPDATE attempt_output_usage SET
        bytes=bytes-length(CAST(OLD.content AS BLOB)), rows=rows-1
    WHERE attempt_id=OLD.attempt_id;
END;

CREATE TRIGGER attempt_output_usage_update AFTER UPDATE OF content,attempt_id ON attempt_output
BEGIN
    UPDATE attempt_output_usage SET
        bytes=bytes-length(CAST(OLD.content AS BLOB)), rows=rows-1
    WHERE attempt_id=OLD.attempt_id AND OLD.attempt_id<>NEW.attempt_id;
    UPDATE attempt_output_usage SET
        bytes=bytes+length(CAST(NEW.content AS BLOB)), rows=rows+1
    WHERE attempt_id=NEW.attempt_id AND OLD.attempt_id<>NEW.attempt_id;
    UPDATE attempt_output_usage SET
        bytes=bytes+length(CAST(NEW.content AS BLOB))-length(CAST(OLD.content AS BLOB))
    WHERE attempt_id=NEW.attempt_id AND OLD.attempt_id=NEW.attempt_id;
END;

-- The history remains inspectable after output bytes are deliberately removed.
CREATE TABLE output_pruning (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    pruned_at_ms INTEGER NOT NULL CHECK (pruned_at_ms >= 0),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0)
) STRICT;

-- Bytes removed in bounded batches before an attempt's output is fully pruned.
CREATE TABLE output_pruning_progress (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    size_bytes INTEGER NOT NULL DEFAULT 0 CHECK (size_bytes >= 0),
    removed_records INTEGER NOT NULL DEFAULT 0 CHECK (removed_records >= 0)
) STRICT;

-- Attempts already admitted to retention remain eligible for directory cleanup
-- if the retention policy changes before cleanup finishes.
CREATE TABLE evidence_cleanup_admissions (
    attempt_id INTEGER PRIMARY KEY REFERENCES attempts(id),
    admitted_at_ms INTEGER NOT NULL CHECK (admitted_at_ms >= 0)
) STRICT;

CREATE TABLE project_retention (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    days INTEGER NOT NULL CHECK (days BETWEEN 0 AND 365000),
    version INTEGER NOT NULL CHECK (version > 0)
) STRICT;

-- Limits apply to the whole instance allocation because SQLite and its WAL are
-- shared by projects. Each project can choose when its closed evidence is shed.
CREATE TABLE project_storage_limits (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    max_bytes INTEGER NOT NULL CHECK (max_bytes BETWEEN 1048576 AND 1099511627776),
    max_files INTEGER NOT NULL CHECK (max_files BETWEEN 16 AND 10000000)
) STRICT;

-- A conservative instance-wide admission watermark. Writers advance it in the
-- same transaction as output or artifact reservations; housekeeping reconciles
-- it against physical allocation only if no writer changed its generation.
CREATE TABLE instance_storage_admission (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    projected_bytes INTEGER NOT NULL CHECK (projected_bytes >= 0),
    projected_files INTEGER NOT NULL CHECK (projected_files >= 0),
    generation INTEGER NOT NULL CHECK (generation >= 0),
    known_bytes INTEGER NOT NULL DEFAULT 0 CHECK (known_bytes >= 0),
    known_files INTEGER NOT NULL DEFAULT 0 CHECK (known_files >= 0)
) STRICT;

-- Runner segments are probed by project, so their baselines must not be
-- compared with another project's logs or the shared SQLite/root baseline.
CREATE TABLE instance_runner_log_baselines (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    files INTEGER NOT NULL CHECK (files >= 0)
) STRICT;

-- Automatic accounting scans a bounded number of directory entries per turn.
-- Its cursor is durable. A walk in progress is never restarted: when it settles,
-- the claims admitted since its base (the projection at its start, less the claims
-- of reservations then pending) are added to the measurement, and a changed
-- admission generation schedules the next walk.
CREATE TABLE instance_allocation_scan (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    generation INTEGER NOT NULL CHECK (generation >= 0),
    revision INTEGER NOT NULL CHECK (revision >= 0),
    frames_json TEXT NOT NULL,
    bytes INTEGER NOT NULL CHECK (bytes >= 0),
    files INTEGER NOT NULL CHECK (files >= 0),
    database_bytes INTEGER NOT NULL CHECK (database_bytes >= 0),
    wal_bytes INTEGER NOT NULL CHECK (wal_bytes >= 0),
    runner_log_bytes INTEGER NOT NULL CHECK (runner_log_bytes >= 0),
    evidence_bytes INTEGER NOT NULL CHECK (evidence_bytes >= 0),
    evidence_entries INTEGER NOT NULL CHECK (evidence_entries >= 0),
    directory_entries INTEGER NOT NULL CHECK (directory_entries >= 0),
    entries_visited INTEGER NOT NULL CHECK (entries_visited >= 0),
    complete INTEGER NOT NULL CHECK (complete IN (0,1,2)),
    base_bytes INTEGER NOT NULL DEFAULT 0,
    base_files INTEGER NOT NULL DEFAULT 0,
    rescan INTEGER NOT NULL DEFAULT 0 CHECK (rescan IN (0,1))
) STRICT;

-- A bounded pass over closed attempts can resume without revisiting the same
-- preserved directories on every storage cleanup.
CREATE TABLE evidence_sweep (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    last_attempt_id INTEGER NOT NULL DEFAULT 0 CHECK (last_attempt_id >= 0),
    active_attempt_id INTEGER NOT NULL DEFAULT 0 CHECK (active_attempt_id >= 0),
    last_step_id INTEGER NOT NULL DEFAULT 0 CHECK (last_step_id >= 0),
    last_artifact_id INTEGER NOT NULL DEFAULT 0 CHECK (last_artifact_id >= 0),
    dirty INTEGER NOT NULL DEFAULT 0 CHECK (dirty IN (0,1)),
    complete INTEGER NOT NULL DEFAULT 0 CHECK (complete IN (0,1)),
    pressure INTEGER NOT NULL DEFAULT 0 CHECK (pressure IN (0,1)),
    next_eligible_at_ms INTEGER NOT NULL DEFAULT 0 CHECK (next_eligible_at_ms >= 0)
) STRICT;

-- Interactive read-only providers retain evidence without creating execution attempts.
CREATE TABLE evidence_pins (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(id) = 32 AND id NOT GLOB '*[^0-9a-f]*'),
    project_id INTEGER NOT NULL REFERENCES projects(id),
    directory_identity TEXT NOT NULL,
    owner_identity TEXT NOT NULL,
    guardian_identity TEXT NOT NULL
) STRICT;
CREATE INDEX ix_evidence_pins_project ON evidence_pins(project_id);

CREATE TABLE artifacts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    media_type TEXT NOT NULL CHECK (length(trim(media_type)) > 0),
    relative_path TEXT NOT NULL UNIQUE CHECK (length(relative_path) > 0),
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    checksum_sha256 TEXT CHECK (checksum_sha256 IS NULL OR length(checksum_sha256) = 64),
    source_tree TEXT CHECK (source_tree IS NULL OR length(source_tree) IN (40,64)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    pruning_requested_at_ms INTEGER CHECK (pruning_requested_at_ms >= created_at_ms),
    pruned_at_ms INTEGER CHECK (pruned_at_ms >= created_at_ms),
    needs_compaction INTEGER NOT NULL DEFAULT 1 CHECK (needs_compaction IN (0,1))
) STRICT;

-- A reservation is committed before bytes enter state storage. Recovery can finish
-- a complete copy or discard a partial one without losing its source attribution.
CREATE TABLE artifact_reservations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    attempt_id INTEGER NOT NULL REFERENCES attempts(id),
    name TEXT NOT NULL,
    media_type TEXT NOT NULL,
    relative_path TEXT NOT NULL UNIQUE,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    checksum_sha256 TEXT NOT NULL CHECK (length(checksum_sha256) = 64),
    source_tree TEXT NOT NULL CHECK (length(source_tree) IN (40,64)),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    shared INTEGER NOT NULL DEFAULT 0 CHECK (shared IN (0,1))
) STRICT;

-- A repeated named worker artifact can serve several steps of one attempt.
-- Keep each observation's provenance and the original artifact's public ID.
CREATE TABLE artifact_observations (
    relative_path TEXT PRIMARY KEY,
    artifact_id INTEGER NOT NULL REFERENCES artifacts(id),
    source_tree TEXT NOT NULL CHECK (length(source_tree) IN (40,64))
) STRICT;
CREATE INDEX ix_artifact_observations_id ON artifact_observations(artifact_id,source_tree);

CREATE TABLE artifact_compaction_hashes (
    artifact_id INTEGER PRIMARY KEY REFERENCES artifacts(id),
    identity TEXT NOT NULL,
    bytes_read INTEGER NOT NULL CHECK (bytes_read >= 0),
    hash_state BLOB NOT NULL,
    source_after_id INTEGER NOT NULL DEFAULT 0 CHECK (source_after_id >= 0)
) STRICT;

-- Only multiply linked inodes need a durable seen set for the allocation walk.
CREATE TABLE instance_allocation_links (
    device INTEGER NOT NULL,
    inode INTEGER NOT NULL,
    PRIMARY KEY(device,inode)
) STRICT, WITHOUT ROWID;

-- Eligibility can change behind a bounded sweep cursor between Storage applies.
-- Mark that pass stale; the next sweep restarts at the oldest attempt.
CREATE TRIGGER evidence_sweep_task_closed AFTER UPDATE OF closed_at_ms ON tasks
WHEN OLD.closed_at_ms IS NOT NEW.closed_at_ms
BEGIN
    UPDATE evidence_sweep SET dirty=1 WHERE project_id=NEW.project_id;
END;
CREATE TRIGGER evidence_sweep_reservation_released AFTER DELETE ON artifact_reservations
BEGIN
    UPDATE evidence_sweep SET dirty=1 WHERE project_id=(SELECT project_id FROM attempts WHERE id=OLD.attempt_id);
END;
CREATE TRIGGER evidence_sweep_admitted AFTER INSERT ON evidence_cleanup_admissions
BEGIN
    UPDATE evidence_sweep SET dirty=1 WHERE project_id=(SELECT project_id FROM attempts WHERE id=NEW.attempt_id);
END;
CREATE TRIGGER evidence_sweep_policy_added AFTER INSERT ON project_retention
BEGIN
    UPDATE evidence_sweep SET dirty=1 WHERE project_id=NEW.project_id;
END;
CREATE TRIGGER evidence_sweep_policy_changed AFTER UPDATE OF days,version ON project_retention
BEGIN
    UPDATE evidence_sweep SET dirty=1 WHERE project_id=NEW.project_id;
END;

-- Owner-started agent runs of one project: read-only investigations ("agent reports") and
-- fixes. Neither is a task. A report changes nothing about a task, revision or attempt. A
-- running row is owned by the agent process holding the project's investigation lease.
CREATE TABLE investigations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL REFERENCES projects(id),
    -- The task the owner pointed at; NULL looks at the project and its current task.
    task_id INTEGER,
    question TEXT CHECK (question IS NULL OR length(trim(question)) > 0),
    requester_kind TEXT NOT NULL CHECK (requester_kind IN ('human', 'ai')),
    requester TEXT NOT NULL CHECK (length(trim(requester)) > 0),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    state TEXT NOT NULL CHECK (state IN ('running', 'finished', 'failed', 'timed_out', 'over_budget', 'stopped', 'unverified')),
    -- The limits in force when it started.
    time_limit_ms INTEGER NOT NULL CHECK (time_limit_ms > 0),
    cost_limit_microusd INTEGER NOT NULL CHECK (cost_limit_microusd > 0),
    stop_requested_by TEXT CHECK (length(trim(stop_requested_by)) > 0),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    finished_at_ms INTEGER CHECK (finished_at_ms >= started_at_ms),
    -- Why it ended without a report.
    reason TEXT CHECK (length(trim(reason)) > 0),
    -- Uncached input, as for model_calls. NULL means the provider reported nothing.
    input_tokens INTEGER CHECK (input_tokens >= 0),
    cache_read_tokens INTEGER CHECK (cache_read_tokens >= 0),
    cache_write_tokens INTEGER CHECK (cache_write_tokens >= 0),
    output_tokens INTEGER CHECK (output_tokens >= 0),
    cost_microusd INTEGER CHECK (cost_microusd >= 0),
    -- The report; only a finished investigation has one.
    what_happened TEXT CHECK (length(trim(what_happened)) > 0),
    cause TEXT CHECK (length(trim(cause)) > 0),
    ktask_defect TEXT CHECK (length(trim(ktask_defect)) > 0),
    -- A fix keeps its record in agent_fixes; its question is the owner's instruction.
    kind TEXT NOT NULL DEFAULT 'report' CHECK (kind IN ('report', 'fix')),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    CHECK ((state = 'running') = (finished_at_ms IS NULL)),
    CHECK ((state = 'finished' AND kind = 'report') = (what_happened IS NOT NULL)),
    CHECK ((state = 'finished' AND kind = 'report') = (cause IS NOT NULL)),
    CHECK ((state = 'finished' AND kind = 'report') OR ktask_defect IS NULL),
    CHECK (state <> 'unverified' OR kind = 'fix'),
    CHECK ((state IN ('running', 'finished')) = (reason IS NULL))
) STRICT;
CREATE UNIQUE INDEX ux_investigations_running ON investigations(project_id) WHERE state = 'running';
CREATE INDEX ix_investigations_project ON investigations(project_id, id);

-- What an investigation did and found while it ran; kept however it ended.
CREATE TABLE investigation_progress (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    kind TEXT NOT NULL CHECK (kind IN ('status', 'finding', 'activity')),
    message TEXT NOT NULL CHECK (length(trim(message)) > 0),
    PRIMARY KEY (investigation_id, sequence)
) WITHOUT ROWID, STRICT;

-- The records, evidence and log lines a finished report cites for its cause.
CREATE TABLE investigation_references (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    kind TEXT NOT NULL CHECK (kind IN ('event', 'attempt', 'step', 'evidence', 'log', 'file', 'command')),
    target TEXT NOT NULL CHECK (length(trim(target)) > 0),
    detail TEXT NOT NULL CHECK (length(trim(detail)) > 0),
    -- Whether the cited event, attempt or step exists in the project; NULL: not checked.
    verified INTEGER CHECK (verified IN (0, 1)),
    PRIMARY KEY (investigation_id, ordinal)
) WITHOUT ROWID, STRICT;

-- The proposed fix of a finished report, in order. Nothing here is ever applied by ktask.
CREATE TABLE investigation_fix_steps (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    class TEXT NOT NULL CHECK (class IN ('ktask_action', 'configuration', 'repository', 'host', 'owner')),
    action TEXT NOT NULL CHECK (length(trim(action)) > 0),
    -- A step that gets around a problem without repairing it.
    workaround INTEGER NOT NULL CHECK (workaround IN (0, 1)),
    PRIMARY KEY (investigation_id, ordinal)
) WITHOUT ROWID, STRICT;

-- A fix's own record. Its state, model, limits, requester, progress and usage are the
-- investigations row of kind 'fix'.
CREATE TABLE agent_fixes (
    investigation_id INTEGER PRIMARY KEY REFERENCES investigations(id),
    -- The report whose proposed steps it carries out; NULL follows the instruction.
    report_id INTEGER REFERENCES investigations(id),
    resume INTEGER NOT NULL CHECK (resume IN (0, 1)),
    -- Capability of the fix agent's command callback; valid only while the fix runs.
    token TEXT NOT NULL CHECK (length(token) > 0),
    runner_was_running INTEGER NOT NULL DEFAULT 0 CHECK (runner_was_running IN (0, 1)),
    paused_task_id INTEGER,
    continued INTEGER NOT NULL DEFAULT 0 CHECK (continued IN (0, 1)),
    summary TEXT CHECK (length(trim(summary)) > 0),
    verification TEXT CHECK (length(trim(verification)) > 0)
) STRICT;

-- Every step of a fix and its result, in the order they happened.
CREATE TABLE agent_fix_steps (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    source TEXT NOT NULL CHECK (source IN ('supervisor', 'ktask', 'agent', 'git')),
    action TEXT NOT NULL CHECK (length(trim(action)) > 0),
    result TEXT NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('applied', 'failed', 'refused', 'left_for_owner')),
    PRIMARY KEY (investigation_id, sequence)
) WITHOUT ROWID, STRICT;

-- The files and settings a fix changed, and where it put work it found.
CREATE TABLE agent_fix_changes (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    sequence INTEGER NOT NULL CHECK (sequence > 0),
    kind TEXT NOT NULL CHECK (kind IN ('file', 'setting', 'stash', 'commit', 'recovery_ref', 'uncommitted')),
    target TEXT NOT NULL CHECK (length(trim(target)) > 0),
    detail TEXT NOT NULL,
    PRIMARY KEY (investigation_id, sequence)
) WITHOUT ROWID, STRICT;

-- What a fix repeats to verify itself, before it changed anything and after.
CREATE TABLE agent_fix_probes (
    investigation_id INTEGER NOT NULL REFERENCES investigations(id),
    ordinal INTEGER NOT NULL CHECK (ordinal > 0),
    kind TEXT NOT NULL CHECK (kind IN ('check', 'dependency', 'work_tree', 'command')),
    target TEXT NOT NULL CHECK (length(trim(target)) > 0),
    -- NULL: not run (a check the fix added has no result from before).
    passed_before INTEGER CHECK (passed_before IN (0, 1)),
    passed_after INTEGER CHECK (passed_after IN (0, 1)),
    detail TEXT,
    PRIMARY KEY (investigation_id, ordinal)
) WITHOUT ROWID, STRICT;

-- Time and cost one report or fix of this project may use. A missing row means the defaults.
CREATE TABLE project_investigation_limits (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id),
    row_version INTEGER NOT NULL CHECK (row_version > 0),
    time_limit_ms INTEGER NOT NULL CHECK (time_limit_ms BETWEEN 1000 AND 86400000),
    cost_limit_microusd INTEGER NOT NULL CHECK (cost_limit_microusd BETWEEN 10000 AND 1000000000),
    fix_time_limit_ms INTEGER NOT NULL DEFAULT 1800000 CHECK (fix_time_limit_ms BETWEEN 1000 AND 86400000),
    fix_cost_limit_microusd INTEGER NOT NULL DEFAULT 5000000 CHECK (fix_cost_limit_microusd BETWEEN 10000 AND 1000000000)
) STRICT;

CREATE INDEX ix_tasks_history ON tasks(project_id, closed_at_ms DESC, id DESC);
CREATE INDEX ix_tasks_origin ON tasks(origin_task_id, order_key) WHERE origin_task_id IS NOT NULL;
CREATE INDEX ix_revisions_ready ON task_revisions(task_id, lifecycle, revision DESC);
CREATE INDEX ix_task_links_related ON task_links(related_task_id, project_id);
CREATE INDEX ix_attempts_project ON attempts(project_id, id);
CREATE INDEX ix_attempts_revision ON attempts(task_id, revision);
CREATE INDEX ix_sessions_task ON ai_sessions(task_id, project_id);
CREATE INDEX ix_steps_session ON attempt_steps(session_id);
CREATE INDEX ix_steps_check ON attempt_steps(project_check_id);
CREATE INDEX ix_steps_repeat_check ON attempt_steps(attempt_id, repeat_check_after_step, id)
    WHERE repeat_check_run IS NOT NULL;
CREATE INDEX ix_steps_check_source ON attempt_steps(project_id, source_tree, command, working_directory, id DESC)
    WHERE role='check' AND reused_from_step_id IS NULL AND state IN ('succeeded','failed');
CREATE INDEX ix_criteria_results_definition ON criterion_results(task_id, revision, criterion_ordinal);
CREATE INDEX ix_calls_project ON model_calls(project_id, id);
CREATE INDEX ix_calls_task ON model_calls(task_id, revision, id);
CREATE INDEX ix_calls_step ON model_calls(step_id);
CREATE INDEX ix_calls_session ON model_calls(session_id);
CREATE INDEX ix_questions_attempt ON questions(attempt_id, id);
CREATE INDEX ix_events_project ON events(project_id, id);
CREATE INDEX ix_events_task ON events(task_id, id);
CREATE INDEX ix_events_attempt ON events(attempt_id, id);

-- The stage and its timestamp commit together, including during checkpoint recovery.
-- Keep the event shape in sync with Service::begin_checkpoint in src/application/delivery.rs.
CREATE TRIGGER workflow_delivery_transition AFTER UPDATE OF stage ON attempt_delivery
WHEN old.stage <> new.stage
BEGIN
    INSERT INTO events(project_id, task_id, attempt_id, occurred_at_ms, kind, level, message)
        SELECT project_id, task_id, id, CAST(unixepoch('subsec') * 1000 AS INTEGER),
            'workflow.delivery', 'info', new.stage
        FROM attempts WHERE id = new.attempt_id;
END;
CREATE INDEX ix_artifacts_attempt ON artifacts(attempt_id, id);
CREATE INDEX ix_artifacts_content ON artifacts(checksum_sha256,size_bytes,needs_compaction,id)
    WHERE pruned_at_ms IS NULL AND pruning_requested_at_ms IS NULL;
CREATE INDEX ix_artifacts_compaction ON artifacts(id) WHERE needs_compaction=1;
CREATE INDEX ix_artifact_reservations_attempt ON artifact_reservations(attempt_id);

CREATE VIEW task_details AS
SELECT t.*, r.revision, r.lifecycle AS revision_lifecycle,
    coalesce(r.kind, draft.kind) AS kind, coalesce(r.title, draft.title) AS title,
    coalesce(r.goal, draft.goal) AS goal, r.attempt_limit, r.attempt_timeout_ms,
    draft.revision AS pending_revision, draft.title AS pending_title, draft.goal AS pending_goal,
    a.id AS latest_attempt_id, a.state AS attempt_state, a.revision AS attempt_revision,
    a.wait_reason, a.waiting_since_ms, a.resume_at_ms, a.active_ms,
    -- The task state machine (docs/USECASES.md): live attempt, then approval, then failure.
    CASE WHEN t.lifecycle NOT IN ('new', 'ready') THEN t.lifecycle
         WHEN a.state IN ('running', 'paused', 'waiting') THEN a.state
         WHEN EXISTS(SELECT 1 FROM task_requirements req WHERE req.task_id=t.id
              AND req.state='waiting' AND (req.attempt_id IS NULL OR req.requested_by_kind<>'ai'
              OR req.necessity IS 'confirmed')
              AND NOT EXISTS (SELECT 1 FROM attempts ended WHERE ended.id=req.attempt_id
                              AND ended.state='interrupted')) THEN 'dependency_wait'
         WHEN r.revision IS NULL OR draft.revision IS NOT NULL THEN 'new'
         WHEN a.state = 'failed' AND t.reset_pending = 0 THEN 'failed'
         ELSE 'ready' END AS status,
    (SELECT count(*) FROM attempts spent WHERE spent.task_id = t.id AND spent.number > t.counted_from
        AND (spent.state = 'succeeded' OR (spent.state = 'failed'
            AND spent.failure_category IN ('check', 'review', 'validation', 'agent', 'unknown')))) AS attempts_used,
    (SELECT count(*) FROM discussion_messages m WHERE m.task_id = t.id) AS discussion_messages,
    (SELECT count(*) FROM discussion_messages m WHERE m.task_id = t.id AND m.author_kind = 'ai'
        AND m.id > coalesce((SELECT seen_message_id FROM discussion_reads WHERE task_id = t.id), 0)
    ) AS new_discussion_messages
FROM tasks t
LEFT JOIN task_revisions r ON r.task_id = t.id AND r.revision =
    (SELECT max(revision) FROM task_revisions WHERE task_id = t.id AND lifecycle = 'ready')
LEFT JOIN task_revisions draft ON draft.task_id = t.id AND draft.revision =
    (SELECT max(revision) FROM task_revisions WHERE task_id = t.id AND lifecycle = 'draft'
        AND revision > coalesce(r.revision, 0))
LEFT JOIN attempts a ON a.task_id = t.id AND a.number = (SELECT max(number) FROM attempts WHERE task_id = t.id);
CREATE VIEW queue_tasks AS SELECT * FROM task_details WHERE closed_at_ms IS NULL;
CREATE VIEW history_tasks AS SELECT * FROM task_details WHERE closed_at_ms IS NOT NULL;
-- Running work is pinned by its attempt, not a second mutable task-state field.
CREATE VIEW current_tasks AS
SELECT * FROM queue_tasks q WHERE q.id = (
    SELECT candidate.id FROM queue_tasks candidate WHERE candidate.project_id = q.project_id
    ORDER BY CASE WHEN candidate.attempt_state = 'running' THEN 0 ELSE 1 END, candidate.order_key LIMIT 1
);
