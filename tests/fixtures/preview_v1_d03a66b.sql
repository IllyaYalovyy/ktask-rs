-- Tables used by the read-only preview test, from V1 at d03a66b.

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
    agent_network INTEGER NOT NULL DEFAULT 0 CHECK (agent_network IN (0, 1)),
    -- Run mode and planner approval the project started with. They apply until the project
    -- saves its own preferences file; later changes to the user defaults never reach it.
    initial_continuation TEXT NOT NULL DEFAULT 'queue' CHECK (initial_continuation IN ('single', 'queue')),
    initial_planner_approval TEXT NOT NULL DEFAULT 'automatic' CHECK (initial_planner_approval IN ('automatic', 'review_required')),
    -- The model profile this project inherits from; NULL inherits the user defaults alone.
    -- A profile a project selects cannot be deleted.
    profile_id INTEGER REFERENCES model_profiles(id),
    transcript_recovery_cursor INTEGER NOT NULL DEFAULT 0 CHECK (transcript_recovery_cursor >= 0)
) STRICT;

CREATE TABLE project_models (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'operator')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0),
    PRIMARY KEY (project_id, role)
) STRICT;

CREATE TABLE default_models (
    role TEXT PRIMARY KEY CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'operator')),
    provider TEXT NOT NULL CHECK (length(trim(provider)) > 0),
    model TEXT NOT NULL CHECK (length(trim(model)) > 0),
    effort TEXT CHECK (length(trim(effort)) > 0)
) STRICT;

CREATE TABLE user_defaults (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    row_version INTEGER NOT NULL CHECK (row_version > 0),
    agent_network INTEGER NOT NULL CHECK (agent_network IN (0, 1)),
    check_before_task INTEGER NOT NULL CHECK (check_before_task IN (0, 1)),
    check_timeout_ms INTEGER NOT NULL CHECK (check_timeout_ms > 0),
    continuation TEXT NOT NULL CHECK (continuation IN ('single', 'queue')),
    planner_approval TEXT NOT NULL CHECK (planner_approval IN ('automatic', 'review_required')),
    delivery_mode TEXT NOT NULL CHECK (delivery_mode IN ('local', 'direct', 'pr')),
    -- The profile a newly registered project selects.
    default_profile_id INTEGER REFERENCES model_profiles(id)
) STRICT;

CREATE TABLE tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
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
    closed_at_ms INTEGER CHECK (closed_at_ms >= created_at_ms),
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
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    decided_at_ms INTEGER CHECK (decided_at_ms >= created_at_ms),
    decided_by_kind TEXT CHECK (decided_by_kind IN ('human', 'ai', 'system')),
    decided_by TEXT,
    PRIMARY KEY (task_id, revision),
    CHECK ((lifecycle = 'draft' AND decided_at_ms IS NULL AND decided_by_kind IS NULL AND decided_by IS NULL)
        OR (lifecycle <> 'draft' AND decided_at_ms IS NOT NULL AND decided_by_kind IS NOT NULL
            AND decided_by IS NOT NULL AND length(trim(decided_by)) > 0))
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
