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
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'ops')),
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
-- selected profile, then the user defaults. Revisions pin the executor. Oversight takes
-- the project's current defaults at run admission.
CREATE TABLE project_models (
    project_id INTEGER NOT NULL REFERENCES projects(id),
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'ops')),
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

-- Review lenses: named specialist review instructions. A row with a NULL project_id is user
-- scope; a row with a project_id overrides the user scope and the built-in lenses by name.
-- ktask lens list shows the lenses available to the project. Selected lenses are copied into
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
    role TEXT PRIMARY KEY CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'ops')),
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
    -- The planner's review of the newest revision: 1 is due, 2 failed and is due again at the
    -- owner's next Run.
    planner_review INTEGER NOT NULL DEFAULT 0 CHECK (planner_review IN (0, 1, 2)),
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

-- The planner's latest review outcome for a revision: for a revision it wrote, on that
-- revision. A kept, merged or rejection-proposed draft still waits for the owner.
CREATE TABLE draft_preparations (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('approve', 'keep', 'revise', 'return', 'merge', 'propose_rejection')),
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    merge_task_id INTEGER REFERENCES tasks(id),
    planner TEXT NOT NULL CHECK (length(trim(planner)) > 0),
    brief_version INTEGER CHECK (brief_version > 0),
    PRIMARY KEY (task_id, revision),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision) ON DELETE CASCADE,
    CHECK ((decision = 'merge') = (merge_task_id IS NOT NULL)),
    CHECK (merge_task_id <> task_id)
) STRICT;

-- The planner's check of a revision against what was already decided. Every written revision
-- is due for it; one that only repeats the text of a checked revision carries its verdict.
CREATE TABLE reversal_checks (
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    verdict TEXT NOT NULL CHECK (verdict IN ('due', 'clear', 'intended', 'mistake', 'undecidable', 'unavailable')),
    evidence TEXT CHECK (length(trim(evidence)) > 0),
    planner TEXT CHECK (length(trim(planner)) > 0),
    brief_version INTEGER CHECK (brief_version > 0),
    PRIMARY KEY (task_id, revision),
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision) ON DELETE CASCADE,
    CHECK ((verdict IN ('due', 'clear')) = (evidence IS NULL)),
    CHECK ((verdict = 'due') = (planner IS NULL))
) STRICT;

-- Knowledge entries an intended change of direction supersedes. They are archived when work
-- carrying the criterion that names them is accepted.
CREATE TABLE superseded_knowledge (
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    entry_id TEXT NOT NULL,
    criterion TEXT NOT NULL,
    PRIMARY KEY (task_id, entry_id)
) STRICT;

-- The commit through which queue review has read the decision documents.
CREATE TABLE decision_reviews (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    commit_oid TEXT NOT NULL CHECK (length(commit_oid) >= 40)
) STRICT;

-- A task's discussion is topics with plain messages. The author's role is derived from
-- the recorded actor.
CREATE TABLE discussion_topics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    UNIQUE (task_id, id)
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
    created_at_ms INTEGER NOT NULL,
    UNIQUE (task_id, id),
    FOREIGN KEY (task_id, topic_id) REFERENCES discussion_topics(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision)
) STRICT;
CREATE INDEX ix_discussion_messages_topic ON discussion_messages(topic_id, id);
CREATE INDEX ix_discussion_ai_messages ON discussion_messages(task_id, id) WHERE author_kind = 'ai';

-- A question only the owner can answer is one message of the task's discussion. It is open
-- while the draft it returned the task to is still that task's pending draft, so a reply the
-- planner acts on, Approve, Edit, Reject or closing the task all end it by themselves.
CREATE TABLE escalations (
    message_id INTEGER PRIMARY KEY,
    task_id INTEGER NOT NULL,
    revision INTEGER NOT NULL,
    question TEXT NOT NULL CHECK (length(trim(question)) > 0),
    -- The project setup problem it asks about, so no other task runs into it and asks again.
    setup_problem TEXT,
    -- The newest owner reply the planner could not act on, and why.
    failed_reply_id INTEGER,
    note TEXT CHECK (length(trim(note)) > 0),
    FOREIGN KEY (task_id, message_id) REFERENCES discussion_messages(task_id, id) ON DELETE CASCADE,
    FOREIGN KEY (task_id, revision) REFERENCES task_revisions(task_id, revision),
    CHECK ((failed_reply_id IS NULL) = (note IS NULL))
) STRICT;
CREATE INDEX ix_escalations_task ON escalations(task_id, revision);

-- The owner's read positions for a whole discussion and for individual displayed topics.
CREATE TABLE discussion_reads (
    task_id INTEGER PRIMARY KEY REFERENCES tasks(id) ON DELETE CASCADE,
    seen_message_id INTEGER NOT NULL CHECK (seen_message_id > 0)
) STRICT;

CREATE TABLE discussion_topic_reads (
    topic_id INTEGER PRIMARY KEY REFERENCES discussion_topics(id) ON DELETE CASCADE,
    seen_message_id INTEGER NOT NULL CHECK (seen_message_id > 0)
) STRICT;

-- Ops' brief of a discussion: one version for each batch of new messages. A version whose
-- call failed keeps the text before it and says why in `note`. `material` marks a version
-- every agent has to see: the text changed or the owner spoke.
CREATE TABLE task_briefs (
    task_id INTEGER NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    version INTEGER NOT NULL CHECK (version > 0),
    -- The newest message this version accounts for, and the newest one its text covers.
    through_message INTEGER NOT NULL CHECK (through_message > 0),
    text_message INTEGER NOT NULL CHECK (text_message BETWEEN 0 AND through_message),
    text TEXT CHECK (length(trim(text)) > 0),
    note TEXT CHECK (length(trim(note)) > 0),
    material INTEGER NOT NULL CHECK (material IN (0, 1)),
    -- The ops model asked, an AI.
    author TEXT NOT NULL CHECK (length(trim(author)) > 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    PRIMARY KEY (task_id, version),
    UNIQUE (task_id, through_message),
    CHECK (note IS NOT NULL OR (text IS NOT NULL AND text_message = through_message))
) STRICT;

-- Project-owned guidance. The generated catalog key travels with local source
-- references, so equal task/message numbers in different instances cannot alias.
CREATE TABLE knowledge_catalogs (
    project_id INTEGER PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    origin TEXT NOT NULL UNIQUE DEFAULT (lower(hex(randomblob(16)))),
    interval_ms INTEGER NOT NULL CHECK (interval_ms >= 0),
    due_at_ms INTEGER NOT NULL,
    source_review_only INTEGER NOT NULL DEFAULT 0 CHECK (source_review_only IN (0,1)),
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
    source_review_pending INTEGER NOT NULL DEFAULT 0 CHECK (source_review_pending IN (0,1)),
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
    role TEXT NOT NULL CHECK (role = 'execution'),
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
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id),
    CHECK (required_version IS NOT NULL OR (version_bound='minimum' AND version_reason IS NULL AND version_dropped=0)),
    CHECK (version_bound='minimum' OR version_reason IS NOT NULL)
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
    rate_waits INTEGER NOT NULL DEFAULT 0 CHECK (rate_waits BETWEEN 0 AND 3),
    wait_reason TEXT CHECK (wait_reason IN ('rate_limit', 'provider_unavailable')),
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
    -- NULL on steps recorded before ktask stored them.
    ktask_version TEXT CHECK (length(trim(ktask_version)) > 0),
    prompt_hash TEXT CHECK (prompt_hash IS NULL OR (role <> 'check' AND length(prompt_hash) = 64)),
    -- The brief version in an AI turn's prompt; 0 when the discussion had none.
    brief_version INTEGER CHECK (brief_version IS NULL OR (role <> 'check' AND brief_version >= 0)),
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
    role TEXT NOT NULL CHECK (role IN ('planning', 'execution', 'review', 'validation', 'remediation', 'ops')),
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

-- One row per action a human owner took on a task, written with the action itself.
-- An action issued by an AI actor is never recorded here.
-- 'promote', 'answer', 'recheck' and 'decline_dependency' remain only on rows recorded while
-- those actions existed; a discussion reply replaced the last three.
CREATE TABLE owner_interventions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    -- The task's latest attempt when the owner acted; NULL before its first one.
    attempt_id INTEGER,
    action TEXT NOT NULL CHECK (action IN ('approve', 'reject', 'edit', 'move', 'run', 'resume',
        'retry', 'restart', 'pause', 'stop', 'mark_done', 'stop_after', 'cancel', 'supersede',
        'copy', 'breakdown', 'answer', 'reply', 'promote', 'require', 'recheck', 'decline_dependency')),
    actor TEXT NOT NULL CHECK (length(trim(actor)) > 0),
    occurred_at_ms INTEGER NOT NULL CHECK (occurred_at_ms >= 0),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id)
) STRICT;
CREATE INDEX ix_owner_interventions_task ON owner_interventions(task_id, attempt_id);

-- Time work waited on the owner: from the moment it needed them until it was resolved.
-- Active work and provider waits are never part of it, and an interval the supervisor
-- resolves by itself is deleted, because that work never waited on the owner.
CREATE TABLE owner_waits (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id INTEGER NOT NULL REFERENCES tasks(id),
    attempt_id INTEGER,
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    ended_at_ms INTEGER CHECK (ended_at_ms >= started_at_ms),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id)
) STRICT;
CREATE UNIQUE INDEX ux_owner_waits_open ON owner_waits(task_id) WHERE ended_at_ms IS NULL;
CREATE INDEX ix_owner_waits_task ON owner_waits(task_id, attempt_id);

-- The phase event identifies a repair even if a replan reuses its displayed round number.
CREATE TABLE repair_rounds (
    event_id INTEGER PRIMARY KEY REFERENCES events(id) ON DELETE CASCADE,
    round INTEGER NOT NULL CHECK (round BETWEEN 1 AND 10),
    stage TEXT NOT NULL CHECK (stage IN ('baseline','verify','validate')),
    check_name TEXT,
    summary TEXT,
    timeout_reason TEXT CHECK ((stage<>'baseline' OR timeout_reason IS NOT NULL) AND (stage<>'validate' OR timeout_reason IS NULL)),
    worker_claim TEXT,
    closed INTEGER NOT NULL DEFAULT 0 CHECK (closed IN (0,1)),
    CHECK ((stage IN ('baseline','verify')) = (check_name IS NOT NULL))
) STRICT;

-- The final judge's call at the end of every round: is the work getting closer to done, and is
-- this the right direction? One row per validation verdict. A redirect carries the plan the
-- worker follows next; a question carries what the owner is asked. Rows are read by task, so
-- they carry across attempts, restarts and replans.
CREATE TABLE direction_calls (
    step_id INTEGER PRIMARY KEY REFERENCES attempt_steps(id),
    attempt_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    repair_round INTEGER NOT NULL CHECK (repair_round BETWEEN 0 AND 10),
    call TEXT NOT NULL CHECK (call IN ('improving', 'redirect', 'question')),
    evidence TEXT NOT NULL CHECK (length(trim(evidence)) > 0),
    plan TEXT CHECK (plan IS NULL OR length(trim(plan)) > 0),
    question TEXT CHECK (question IS NULL OR length(trim(question)) > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    CHECK ((call = 'redirect') = (plan IS NOT NULL) AND (call = 'question') = (question IS NOT NULL)),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id)
) STRICT;

-- What the ops model wrote or did: the sentence for a failure, fault or owner-needed item, a
-- routine case it settled or passed on, and an owner request it carried out or declined. The
-- AI author is `author`; `evidence` is what it rested on. `subject` is the SHA-256 of a
-- summarized raw text, or names the routine case, so neither is asked about twice. A summary
-- without a sentence records that ops gave no usable one: the raw text keeps showing.
CREATE TABLE ops_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    attempt_id INTEGER,
    kind TEXT NOT NULL CHECK (kind IN ('summary', 'settled', 'passed_on', 'action', 'declined')),
    subject TEXT NOT NULL CHECK (length(trim(subject)) > 0),
    sentence TEXT CHECK (sentence IS NULL OR length(trim(sentence)) > 0),
    evidence TEXT CHECK (evidence IS NULL OR length(trim(evidence)) > 0),
    author TEXT NOT NULL CHECK (length(trim(author)) > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    CHECK (kind = 'summary' OR sentence IS NOT NULL),
    CHECK (kind NOT IN ('settled', 'action') OR evidence IS NOT NULL),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id)
) STRICT;
CREATE INDEX ix_ops_records_task ON ops_records(task_id, kind, subject);

-- The one cause the ops model tagged on a failed check, a blocker, a remediation turn, a failed
-- attempt or an owner escalation, from a short fixed list (`application::cause`), with its
-- one-sentence reason. `unknown` is the cause of a record ops could not tag. Time and cost lost
-- are read from the tagged record itself, never copied here.
CREATE TABLE failure_causes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id INTEGER NOT NULL,
    task_id INTEGER NOT NULL,
    source TEXT NOT NULL CHECK (source IN ('check', 'blocker', 'remediation', 'attempt', 'escalation')),
    attempt_id INTEGER,
    step_id INTEGER REFERENCES attempt_steps(id),
    message_id INTEGER,
    cause TEXT NOT NULL CHECK (cause IN ('task_defect', 'unrelated_test', 'flaky_test', 'environment', 'login_or_limit', 'protocol', 'scope', 'prerequisite', 'unknown')),
    reason TEXT NOT NULL CHECK (length(trim(reason)) > 0),
    author TEXT NOT NULL CHECK (length(trim(author)) > 0),
    recorded_at_ms INTEGER NOT NULL CHECK (recorded_at_ms >= 0),
    CHECK ((source IN ('check', 'blocker', 'remediation')) = (step_id IS NOT NULL)),
    CHECK ((source <> 'escalation') = (attempt_id IS NOT NULL)),
    CHECK ((source = 'escalation') = (message_id IS NOT NULL)),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id),
    FOREIGN KEY (attempt_id, task_id) REFERENCES attempts(id, task_id),
    FOREIGN KEY (task_id, message_id) REFERENCES discussion_messages(task_id, id) ON DELETE CASCADE
) STRICT;
CREATE UNIQUE INDEX ux_failure_causes_step ON failure_causes(step_id) WHERE step_id IS NOT NULL;
CREATE UNIQUE INDEX ux_failure_causes_attempt ON failure_causes(attempt_id) WHERE source = 'attempt';
CREATE UNIQUE INDEX ux_failure_causes_message ON failure_causes(message_id) WHERE message_id IS NOT NULL;
CREATE INDEX ix_failure_causes_project ON failure_causes(project_id, cause);

-- The factory report: how many delivered tasks, across every project, pass between two reports.
-- One row once the owner changes it; the default (25) applies until then.
CREATE TABLE factory_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    report_every_tasks INTEGER NOT NULL CHECK (report_every_tasks > 0)
) STRICT;

-- One planner report on the factory, or the note that one could not be written. `delivered` is
-- the number of delivered tasks of every project when the report fell due; the next one falls
-- due `report_every_tasks` later, so a failed report is retried at the next threshold.
CREATE TABLE factory_reports (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    state TEXT NOT NULL CHECK (state IN ('ready', 'failed')),
    delivered INTEGER NOT NULL CHECK (delivered >= 0),
    created_at_ms INTEGER NOT NULL CHECK (created_at_ms >= 0),
    planner TEXT CHECK (length(trim(planner)) > 0),
    summary TEXT CHECK (length(trim(summary)) > 0),
    changes TEXT CHECK (length(trim(changes)) > 0),
    -- What the report proposed and did not file, one line each, with the reason.
    omitted TEXT CHECK (length(trim(omitted)) > 0),
    error TEXT CHECK (length(trim(error)) > 0),
    CHECK ((state = 'ready') = (planner IS NOT NULL AND summary IS NOT NULL AND changes IS NOT NULL)),
    CHECK ((state = 'failed') = (error IS NOT NULL)),
    CHECK (state = 'ready' OR omitted IS NULL)
) STRICT;

-- The costliest traps of a report, ranked. The cost is the measured one of the recorded figure
-- `source` names, never a number the planner wrote.
CREATE TABLE factory_report_traps (
    report_id INTEGER NOT NULL REFERENCES factory_reports(id),
    rank INTEGER NOT NULL CHECK (rank BETWEEN 1 AND 3),
    source TEXT NOT NULL CHECK (length(trim(source)) > 0),
    title TEXT NOT NULL CHECK (length(trim(title)) > 0),
    lost_ms INTEGER NOT NULL CHECK (lost_ms >= 0),
    cost_microusd INTEGER CHECK (cost_microusd >= 0),
    evidence TEXT NOT NULL CHECK (length(trim(evidence)) > 0),
    PRIMARY KEY (report_id, rank),
    CHECK (lost_ms > 0 OR cost_microusd > 0)
) STRICT;

-- A task a report filed to improve one metric of its project: the metric and its value when the
-- report filed it, over the project's delivered tasks, and the result the report expected.
CREATE TABLE factory_improvements (
    task_id INTEGER PRIMARY KEY,
    report_id INTEGER NOT NULL REFERENCES factory_reports(id),
    project_id INTEGER NOT NULL,
    metric TEXT NOT NULL CHECK (metric IN ('cost', 'work', 'checks', 'review', 'waits', 'idle', 'interventions', 'owner_wait', 'escaped', 'remediation', 'repair_rounds')),
    baseline REAL NOT NULL CHECK (baseline > 0),
    baseline_tasks INTEGER NOT NULL CHECK (baseline_tasks > 0),
    expected TEXT NOT NULL CHECK (length(trim(expected)) > 0),
    target REAL NOT NULL CHECK (target >= 0),
    FOREIGN KEY (task_id, project_id) REFERENCES tasks(id, project_id)
) STRICT;
CREATE INDEX ix_factory_improvements_project ON factory_improvements(project_id, metric);

-- What a later report measured of an improvement. `pending` is not yet measurable (the task is
-- open, or too few tasks were delivered since); the other verdicts end the checking.
CREATE TABLE factory_report_effects (
    report_id INTEGER NOT NULL REFERENCES factory_reports(id),
    task_id INTEGER NOT NULL REFERENCES factory_improvements(task_id),
    verdict TEXT NOT NULL CHECK (verdict IN ('pending', 'moved', 'not_moved', 'worse', 'withdrawn')),
    measured REAL CHECK (measured >= 0),
    measured_tasks INTEGER NOT NULL CHECK (measured_tasks >= 0),
    note TEXT NOT NULL CHECK (length(trim(note)) > 0),
    proposal TEXT CHECK (length(trim(proposal)) > 0),
    PRIMARY KEY (report_id, task_id),
    CHECK ((verdict IN ('not_moved', 'worse')) = (proposal IS NOT NULL))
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

-- A round start is bounded workflow metadata. It shares the log's order and retention,
-- while the producer budget measures the other output it can limit.
CREATE TABLE repair_round_output (
    event_id INTEGER PRIMARY KEY REFERENCES repair_rounds(event_id) ON DELETE CASCADE,
    attempt_id INTEGER NOT NULL,
    sequence INTEGER NOT NULL,
    UNIQUE (attempt_id, sequence),
    FOREIGN KEY (attempt_id, sequence) REFERENCES attempt_output(attempt_id, sequence) ON DELETE CASCADE
) STRICT;

CREATE VIEW attempt_metered_output AS
SELECT u.attempt_id,
       u.bytes - coalesce((SELECT sum(octet_length(o.content)) FROM repair_round_output r
           JOIN attempt_output o USING (attempt_id, sequence) WHERE r.attempt_id=u.attempt_id), 0) AS bytes,
       u.rows - (SELECT count(*) FROM repair_round_output r WHERE r.attempt_id=u.attempt_id) AS rows
FROM attempt_output_usage u;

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

CREATE INDEX ix_tasks_history ON tasks(project_id, closed_at_ms DESC, id DESC);
CREATE INDEX ix_tasks_origin ON tasks(origin_task_id, order_key) WHERE origin_task_id IS NOT NULL;
CREATE INDEX ix_revisions_ready ON task_revisions(task_id, lifecycle, revision DESC);
CREATE INDEX ix_task_links_related ON task_links(related_task_id, project_id);
CREATE INDEX ix_attempts_project ON attempts(project_id, id);
CREATE INDEX ix_attempts_revision ON attempts(task_id, revision);
CREATE INDEX ix_sessions_task ON ai_sessions(task_id, project_id);
CREATE INDEX ix_steps_session ON attempt_steps(session_id);
CREATE INDEX ix_steps_remediated_task ON attempt_steps(task_id, session_id)
    WHERE role='remediation' AND state='succeeded';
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
CREATE INDEX ix_events_project ON events(project_id, id);
CREATE INDEX ix_events_task ON events(task_id, id);
CREATE INDEX ix_events_attempt ON events(attempt_id, id);

-- An attempt that stops on the owner starts their wait with the same write. A pause that
-- only carries out a pending Stop or Mark done is the owner's own action, not a wait.
CREATE TRIGGER owner_wait_attempt_stopped AFTER UPDATE OF state, wait_reason ON attempts
WHEN old.state <> new.state OR old.wait_reason IS NOT new.wait_reason
BEGIN
    DELETE FROM owner_waits WHERE task_id = new.task_id AND ended_at_ms IS NULL
        AND (new.state = 'running' OR new.wait_reason IN ('rate_limit', 'provider_unavailable'));
    INSERT OR IGNORE INTO owner_waits(task_id, attempt_id, started_at_ms)
        SELECT new.task_id, new.id, CAST(unixepoch('subsec') * 1000 AS INTEGER)
        WHERE new.state IN ('paused', 'failed')
          AND NOT EXISTS (SELECT 1 FROM pending_controls WHERE attempt_id = new.id AND state = 'requested');
END;
-- A wait still open when the next attempt starts was never ended by anyone: drop it.
CREATE TRIGGER owner_wait_attempt_started AFTER INSERT ON attempts
WHEN new.state = 'running'
BEGIN
    DELETE FROM owner_waits WHERE task_id = new.task_id AND ended_at_ms IS NULL;
END;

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

-- A question is open while the draft it returned its task to is that task's pending draft.
CREATE VIEW open_escalations AS
SELECT e.task_id, e.message_id, e.question FROM escalations e
JOIN tasks t ON t.id = e.task_id AND t.closed_at_ms IS NULL
WHERE e.revision = (SELECT max(d.revision) FROM task_revisions d WHERE d.task_id = e.task_id
    AND d.lifecycle = 'draft' AND d.revision > coalesce((SELECT max(r.revision) FROM task_revisions r
        WHERE r.task_id = e.task_id AND r.lifecycle = 'ready'), 0));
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
         WHEN r.revision IS NULL OR draft.revision IS NOT NULL THEN 'new'
         WHEN a.state = 'failed' AND t.reset_pending = 0 THEN 'failed'
         ELSE 'ready' END AS status,
    -- The open question to the owner, if any.
    (SELECT e.question FROM open_escalations e WHERE e.task_id = t.id
        ORDER BY e.message_id DESC LIMIT 1) AS escalation,
    (SELECT count(*) FROM attempts spent WHERE spent.task_id = t.id AND spent.number > t.counted_from
        AND (spent.state = 'succeeded' OR (spent.state = 'failed'
            AND spent.failure_category IN ('check', 'review', 'validation', 'agent', 'unknown')))) AS attempts_used,
    (SELECT count(*) FROM discussion_messages m WHERE m.task_id = t.id) AS discussion_messages,
    (SELECT count(*) FROM discussion_messages m WHERE m.task_id = t.id AND m.author_kind = 'ai'
        AND m.id > coalesce((SELECT seen_message_id FROM discussion_reads WHERE task_id = t.id), 0)
        AND m.id > coalesce((SELECT seen_message_id FROM discussion_topic_reads WHERE topic_id = m.topic_id), 0)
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
-- Running work is pinned by its attempt, not a second mutable task-state field. A task that
-- asked the owner is passed over, so later work goes on while it keeps its place.
CREATE VIEW current_tasks AS
SELECT * FROM queue_tasks q WHERE q.id = (
    SELECT candidate.id FROM queue_tasks candidate WHERE candidate.project_id = q.project_id
    ORDER BY CASE WHEN candidate.attempt_state = 'running' THEN 0
        WHEN EXISTS (SELECT 1 FROM open_escalations e WHERE e.task_id = candidate.id) THEN 2
        ELSE 1 END, candidate.order_key LIMIT 1
);
