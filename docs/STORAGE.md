# Database schema V1

Sources: [initial schema](../migrations/0001_relational_state.sql),
[ordering](../src/storage/ordering.rs), [execution records](../src/storage/execution.rs),
[token normalization](../src/storage/usage.rs).

This is the unreleased first schema. Edit 0001 in place. On open, an existing V1
database is reconciled inside one transaction: the live schema must match its recorded
definition, retained columns are copied into the current definition, and integrity and
foreign keys must pass. Reconciliation refuses retained REAL values because the current
row comparison cannot verify their binary identity. Incompatible edits leave the database unchanged and require the
previous binary or a backup. No conversion migrations are maintained.

## Lifecycle and current task

ktask manages no dependency or toolchain. `tool_generations`, `project_tools`,
`project_tool_epochs`, `provision_policy` and `provision_consents`, and the columns
`attempt_progress.verified_environment`, `attempt_steps.environment_fingerprint` and
`resource_breaches.repair_environment`, are retained from the time it did and are no longer
used: nothing reads them, new rows leave the columns empty or NULL, and deleting a project
still deletes its rows.

If a worker reports that a host-present executable is inaccessible in its provider context, a
local recheck repeats a bounded probe under the worker's project and scratch restrictions. A
failed probe retains the provider-denial marker across later rechecks.

| Record | States | Meaning |
| --- | --- | --- |
| Task | new, ready, blocked, succeeded, succeeded_override, failed_skipped, superseded, cancelled, deleted | Readiness and final resolution, NOT live execution state |
| Revision | draft, ready, rejected, retired | Approval of an exact definition, limits, and model configuration |
| Attempt | running, paused, waiting, succeeded, failed, interrupted, cancelled | Execution state; retry creates another attempt, resume does not |
| Execution session | running, waiting, paused, stopped, completed | Project scheduler intent and stop reason; independent of the attempt |

task_details selects the newest **ready** revision. A newer draft appears separately as
pending_revision/title/goal and does not replace approved inputs. Rejected/retired revisions
are excluded. With no ready revision, the task remains visible but cannot run; its draft can
supply the display title. Attempts always retain their exact revision.

The displayed status combines task readiness/resolution with attempt state; it is a view, not
a second stored lifecycle. Running is pinned by the attempt. Otherwise current is the first
unfinished task in execution order: failure blocks later work, but insertion before non-running
current can make remediation current. A task that asked the owner a question (below) keeps its
place in the queue and is passed over while there is other work; any other new/unapproved current
is never silently skipped.
The task states shown to owners (`application::lifecycle::State`) derive from this view and
the live attempt's state: new → Draft; ready → Pending; running, or waiting for a
provider limit → Running; paused → Paused; failed → Failed;
succeeded/succeeded_override → Done; superseded → Superseded; cancelled (and older deleted or
failed_skipped rows) → Cancelled. Each state offers a fixed set of actions; every command
checks it in the same transaction that changes the task.
Stop sets `tasks.reset_pending` and interrupts the open attempt in one version-checked
transaction after its worker was reaped and its uncommitted changes were stashed. The view
displays ready (Pending) until the next Run clears the flag; attempts and evidence remain.
Stop closes the task's open provider sessions while retaining their records. Run from Pending
and Retry restart the limits: `tasks.counted_from` records how many attempts existed then, and
the attempt limit, the task time limit and the stop rules count only later attempts.
For a running attempt, `pending_controls` stores Stop or Mark done with its reason and actor
before the runner pauses. The runner finishes it under the workspace lease; its receipt records
the named stash, so the request survives the issuing CLI or TUI. Stashing only applies when
the target owns the checkout.
A runner that died leaves its attempt running; whoever next holds the workspace lease (the
TUI's refresh or `run`) settles it to paused with its work kept.

`default_models` and the one-row `user_defaults` hold what a newly registered project starts
with (six role models, agent network, baseline checks, check timeout, planner approval,
delivery mode, default profile). Registration copies the settings into the project. The
initial planner approval applies until the project saves its own preferences file. Existing projects change settings only through
`apply_user_defaults`, after `defaults_preview`.

Role models are resolved, not copied. For each of the six roles the first layer that sets it
wins: the project's own `project_models` row (override), the profile the project selected
(`projects.profile_id`, from `model_profiles`/`model_profile_roles`), then `default_models`.
Clearing an override deletes its row, so the role inherits again. A new task pins the resolved
executor in `revision_models`; the owner can explicitly set it or apply the current default in
a new revision. Review, validation and remediation use the current defaults when an attempt
starts or resumes. A profile selected by a
project or by `user_defaults.default_profile_id` cannot be deleted and cannot drop a role.

Work categories follow the same pinning rule. A category name resolves through the project's
own `work_categories` row (`project_id` set), then the user-scope row (`project_id` NULL),
then the built-in code, documents and art categories compiled into the binary. A new
revision of AI-run work pins the resolved category, whether project checks apply and its
four role templates as a `category_snapshots` row (shared by identical pins) referenced from
`revision_categories`, so editing or deleting a
category never changes a running or resumed attempt. A revision without a row (defined before
categories existed) runs the built-in category of its kind. Human work has no category.
Profiles map roles to models the existing provider adapters run; they never name a new
provider or promise a model's availability.

Review lenses are specialist reviews and follow the same pinning rule. A lens name
resolves through the project's own `review_lenses` row, then the user-scope row, then the
built-in lenses. `ktask lens list` shows the lenses available to the project.
A project's ordered default selection is
`project_lens_defaults`, which a new project starts with the built-in architecture lens in; no rows means the ordinary single review. A new revision of AI-run work
copies the task's own selection, or the project defaults when it makes none, into
`revision_lenses` with the instructions each lens had, so editing a lens or the defaults never
changes a running or resumed attempt. An attempt whose revision pinned lenses reviews each
source state once per lens, in independent read-only sessions, instead of by the single
review. Each finished lens review is kept in `lens_reviews` (with its findings in
`lens_review_findings`) keyed by attempt, repair round, source tree and the lens's position, so
a resumed attempt never repeats a completed review of an unchanged tree. The lenses add no repair
counter: the attempt's `attempt_progress.repair_round` is the one shared budget.

Planner/remediator work uses ordinary tasks, not proposal tables. Approval is a human or AI
decision on the revision. Mark done, Cancel and Supersede close the task without rewriting its
attempts; Copy to queue creates a new task linked by `derived_from`. Changing the task's executor creates a new revision.
An active execution worker may use the supervisor's absolute executable and its attempt token
to file a follow-up draft at the end of the queue, preserving the order of existing work.
The CLI sends the request through a guardian-owned endpoint in the worker's TMPDIR; only the
guardian opens SQLite and applies it. The draft records both origin IDs and AI creator attribution.
A finding the final judge deferred is filed by the supervisor as the same kind of draft, once:
an open task with the same title is named instead.
The same endpoint accepts a bounded missing-dependency request scoped to the live attempt; it
cannot install or satisfy a prerequisite. The worker sandbox cannot write the supervisor's state
root, and the endpoint accepts no other mutation.

## Waiting and limits

Model saves and execution preflight check structure only: the provider is `codex`, `claude`
or `opencode`, provider and model are nonempty, and an explicit effort uses a spelling the
provider accepts. ktask keeps no model catalog and reads no provider model cache; the model
string goes to the provider CLI unchanged and the provider rejects names it does not know when
it runs (OpenCode model IDs retain the vendor prefix). Resume checks
the attempt's pinned revision even if newer settings exist.

Project delivery lives in `project_delivery` with a guarded row version, mode (`local`,
`direct`, or `pr`), remote, base branch, owned PR branch and last published tip. The default
when no row exists is Local via `origin/main`. `attempt_delivery` pins the mode, destination
URL and branch when execution begins. After Stop, a successor keeps the checkpoint but pins
the current project delivery settings; unchanged settings retain the existing handoff intent.
Its stage and checkpoint, fetched-base, pushed-head and
PR URL fields record external side-effect boundaries. Preparation is part of the live
attempt, so its fetch can pause or retry. Pending push head and expected remote tip are
reconciled before fetching a newer base; rebase completion and proof invalidation commit
atomically. Handoff target/claim and repair-origin task retain integration ownership and
the repair counter across applied remediator revisions and prerequisites. After a supervisor crash,
the runner compares Git state and remote refs with this intent before repeating a push or PR call. A
published attempt still requires checks, read-only review and validation tied to its final
tree; a rebase clears earlier proof and regenerates it. Delivery pauses retain the same attempt.
History shares the last dated remote PR observation across a project's attempts with the same
recorded PR URL. An unavailable remote leaves the stored observation intact.

attempts.wait_reason distinguishes rate_limit and provider_unavailable. A wait
records waiting_since_ms and optional resume_at_ms (earliest UTC resume time). A rate limit
normally suspends the same attempt; it is not a failed coding attempt. Wait events retain the
history after the current wait fields clear. No attempt waits for the owner.

A question only the owner can answer ends its attempt as `interrupted` with the changes
stashed, as Stop does, and in one transaction writes one discussion message, a draft revision
and an `escalations` row. The question is open while that draft is the task's pending draft and
the task is not closed; `task_details.escalation` exposes it. A human reply in the same topic
lets the planner write a ready revision, attributed to the planner and citing the reply, which
retires the draft. A reply the planner could not act on is kept with the reason and tried again
by the next run. Opening an older database turns its open and answered questions into
discussion messages.
The `task_requirements` table stores bounded local prerequisites independently of attempts.
An owner declaration establishes a prerequisite before the first
baseline, without opening an attempt. A live worker request carries its attempt and authenticated
guardian token. The supervisor records an independent necessity decision from check evidence
or read-only diagnosis before it honors a worker's request. A previous failed probe only
records availability. Legacy waits based solely on a worker claim reopen for diagnosis.

Probes run from the project root under the managed worker guardian. Every Run or Resume probes
applicable prerequisites in its launching environment, and the remediator settles an unmet one
before baseline checks or AI. When only the owner can provide it, the task asks that one
question. Stop and a question leave a declared prerequisite unverified for the next Run, with
its necessity decision, and drop the unmet requests of the ended attempt.
CLI `show` exposes `waiting_ms` on each attempt and `provider_elapsed_ms` on each role usage
record. Open wait and provider intervals advance on fresh reads; completed intervals stay fixed.
An open wait interval ends at the attempt's recorded finish time if the attempt has ended.
A provider call interrupted by orphan settlement contributes no elapsed time because its end
is unknown. Current Task refreshes live timing, while an open details or statistics dialog
shows the snapshot taken when opened.
A rate limit waits until the provider's named reset time plus one minute; without one it backs
off 1, 2, 4, then every 8 minutes. Limits never fail the task. Provider transport errors before
the next completed turn count as the same outage; a completed turn resets the streak.

Each revision has attempt_limit, attempt_timeout_ms (the task limit) and stage_timeout_ms
(the stage limit), each positive or NULL = unlimited. Both time limits are off by default; when
switched on they are 6 hours and 30 minutes. New, imported and planned tasks default to no time
limits; inserted repairs inherit the failed task's limits.
attempt_limit applies across ALL revisions of the task; a new revision does not reset usage.
attempts_used counts succeeded attempts and failures in check/review/validation/agent/unknown.
Rate-limit, transport, configuration, environment, protocol, timeout, interruption, and cancellation do not
consume the coding-attempt budget. Number is an audit sequence, not budget usage.
Here timeout means an infrastructure/request timeout. Exhausting the active execution limit
is an agent failure and consumes budget; it must not be mislabeled as infrastructure.

attempt_timeout_ms limits cumulative active execution time across the task's attempts, using
the active revision's configured limit. Paused and waiting time never enters active_ms. Start
checks the attempt budget; resume checks elapsed active time and the wait deadline. The
supervisor accounts active time with a monotonic clock, stops work at the limit, and flushes
terminal evidence after worker shutdown. Individual check timeouts remain separate.
Automatic remediator replans share a durable ten-handoff budget with inserted prerequisites.
When prerequisites are inserted at an exhausted coding limit, one retry is reserved in a
new ready revision; old attempts keep their original revision and limits.

## Storage conventions

One SQLite file per instance state root; projects have independent queues. Project names are
nonblank and UNIQUE using SQLite BINARY comparison (case-sensitive). Production, development,
and tests never share roots. Every table is STRICT. PK = primary key, FK = foreign key,
UQ = uniqueness. Integer IDs are AUTOINCREMENT; schema versions are not. NULL means unknown or
absent, not zero. Timestamps/durations are integer milliseconds; money is integer micro-USD.

Every task, including History, has a non-null `order_key`, unique within its project. Keys are
opaque, canonical lowercase hexadecimal fractional strings with no trailing zero. BINARY
string comparison is execution order; keys are not task numbers or hierarchy. The allocator
handles prepend, append, nested insertion, and balanced batches without shifting other tasks.
It considers historical keys too, because they still occupy the ordering space.

FKs are immediate. Updates use NO ACTION, and deletes use NO ACTION unless the reference
specifies ON DELETE CASCADE. Cascades remove a task's discussion rows during project deletion.
There is no selected-revision cycle and no workflow trigger. Shared commands own transitions
and atomic multi-table writes. SQL owns types, required fields, enums, reference integrity,
and uniqueness. Direct SQL is not a command API.

## ERD

Each edge is an actual FK. Labels list composite columns. || = one, o| = zero or one,
o{ = zero or many. Composite uniqueness is retained only where an FK uses that exact scope.

### Definitions

```mermaid
erDiagram
    projects {
        INTEGER id PK
    }
    projects ||--o{ project_models : "project_id"
    projects ||--o{ project_tools : "project_id"
    projects ||--o| project_tool_epochs : "project_id"
    projects ||--o| provision_policy : "project_id"
    projects ||--o{ provision_consents : "project_id"
    tool_generations ||--o{ project_tools : "generation_id"
    tool_generations ||--o{ provision_consents : "source_id"
    model_profiles ||--o{ model_profile_roles : "profile_id"
    model_profiles ||--o{ projects : "profile_id"
    model_profiles ||--o{ user_defaults : "default_profile_id"
    projects ||--o{ project_checks : "project_id"
    projects ||--o{ work_categories : "project_id"
    projects ||--o{ review_lenses : "project_id"
    projects ||--o{ project_lens_defaults : "project_id"
    projects ||--o| project_delivery : "project_id"
    projects ||--o{ pull_request_observations : "project_id"
    projects ||--o| project_retention : "project_id"
    projects ||--o| project_storage_limits : "project_id"
    projects ||--o{ evidence_pins : "project_id"
    projects ||--o| evidence_sweep : "project_id"
    projects ||--o| instance_runner_log_baselines : "project_id"
    projects ||--o| execution_sessions : "project_id"
    tasks o|--o{ execution_sessions : "stopped_after_task"
    tasks o|--o{ execution_sessions : "completion_continuation_task"
    execution_sessions ||--o| launch_storage_pauses : "project_id"
    tasks ||--o{ launch_storage_pauses : "task_id"
    projects ||--o| pending_controls : "project_id"
    projects ||--o{ tasks : "project_id"
    tasks ||--o{ tasks : "recovery_root_id"
    tasks ||--o{ tasks : "origin_task_id"
    attempts ||--o{ tasks : "origin_attempt_id, origin_task_id"
    tasks ||--o{ task_revisions : "task_id"
    tasks ||--o{ task_lifecycle_events : "task_id"
    task_revisions ||--o{ revision_models : "task_id, revision"
    task_revisions ||--o| revision_categories : "task_id, revision"
    category_snapshots ||--o{ revision_categories : "snapshot_id"
    task_revisions ||--o{ revision_lenses : "task_id, revision"
    task_revisions ||--o| draft_preparations : "task_id, revision"
    tasks o|--o{ draft_preparations : "merge_task_id"
    task_revisions ||--o| reversal_checks : "task_id, revision"
    tasks ||--o{ superseded_knowledge : "task_id"
    projects ||--o| decision_reviews : "project_id"
    task_revisions ||--o{ acceptance_criteria : "task_id, revision"
    tasks ||--o{ task_links : "related_task_id, project_id"
    tasks ||--o{ task_links : "task_id, project_id"
    tasks ||--o{ task_requirements : "task_id, project_id"
    attempts o|--o{ task_requirements : "attempt_id, task_id"
    schema_migrations {
        INTEGER version PK
    }
```

### Execution

```mermaid
erDiagram
    task_revisions ||--o{ attempts : "task_id, revision"
    tasks ||--o{ attempts : "task_id, project_id"
    tasks ||--o| pending_controls : "task_id"
    attempts ||--o| pending_controls : "attempt_id"
    tasks o|--o{ ai_sessions : "task_id, project_id"
    projects ||--o{ ai_sessions : "project_id"
    project_checks o|--o{ attempt_steps : "project_check_id, project_id"
    ai_sessions o|--o{ attempt_steps : "session_id, project_id, task_id, role, provider"
    attempts ||--o| attempt_progress : "attempt_id"
    attempts ||--o{ recovery_repairs : "attempt_id, task_id"
    task_revisions ||--o{ recovery_repairs : "task_id, revision"
    attempts ||--o{ lens_reviews : "attempt_id"
    attempt_steps ||--o| lens_reviews : "step_id"
    attempt_steps ||--o| check_timeouts : "step_id"
    attempts ||--o{ resource_breaches : "attempt_id"
    attempts ||--o| resource_pauses : "attempt_id"
    attempts ||--o| attempt_scratch_peaks : "attempt_id"
    projects o|--o{ resource_limit_settings : "project_id"
    projects ||--o{ resource_high_water : "project_id"
    attempts ||--o{ resource_high_water : "attempt_id"
    attempt_steps ||--o| pending_transcripts : "step_id"
    attempts ||--o{ pending_transcripts : "attempt_id"
    lens_reviews ||--o{ lens_review_findings : "attempt_id, repair_round, source_tree, ordinal"
    attempts ||--o| attempt_delivery : "attempt_id"
    attempts o|--o{ attempt_delivery : "handoff_claimed_by"
    tasks o|--o{ attempt_delivery : "handoff_target"
    tasks o|--o{ attempt_delivery : "repair_origin_task"
    attempts ||--o{ attempt_steps : "attempt_id, project_id, task_id, revision"
    attempt_steps o|--o{ attempt_steps : "reused_from_step_id"
    acceptance_criteria ||--o{ criterion_results : "task_id, revision, criterion_ordinal"
    attempt_steps ||--o{ criterion_results : "step_id, task_id, revision"
```

### Discussion

```mermaid
erDiagram
    tasks ||--o{ discussion_topics : "task_id"
    tasks ||--o| discussion_reads : "task_id"
    discussion_topics ||--o| discussion_topic_reads : "topic_id"
    discussion_topics ||--o{ discussion_messages : "task_id, topic_id"
    discussion_messages ||--o| escalations : "task_id, message_id"
    task_revisions ||--o{ escalations : "task_id, revision"
    task_revisions ||--o{ discussion_messages : "task_id, revision"
    tasks ||--o{ task_briefs : "task_id"
```

### Project knowledge

```mermaid
erDiagram
    projects ||--o| knowledge_catalogs : "project_id"
    knowledge_catalogs ||--o{ knowledge_entries : "project_id"
    knowledge_entries ||--o{ knowledge_sources : "project_id, entry_id"
    knowledge_entries ||--o{ knowledge_conflicts : "project_id, first_id"
    knowledge_entries ||--o{ knowledge_conflicts : "project_id, second_id"
    knowledge_entries ||--o{ knowledge_history : "project_id, entry_id"
    knowledge_catalogs ||--o{ knowledge_imports : "project_id"
    knowledge_entries ||--o{ knowledge_imports : "project_id, entry_id"
    knowledge_entries ||--o{ knowledge_publications : "project_id, entry_id"
    knowledge_publications ||--o{ knowledge_publication_exceptions : "entry_id"
    projects ||--o{ knowledge_publication_exceptions : "project_id"
```

### Evidence

```mermaid
erDiagram
    ai_sessions o|--o{ model_calls : "session_id, project_id, provider"
    attempt_steps o|--o{ model_calls : "step_id, project_id, task_id, revision"
    task_revisions o|--o{ model_calls : "task_id, revision"
    tasks o|--o{ model_calls : "task_id, project_id"
    projects ||--o{ model_calls : "project_id"
    tasks ||--o{ owner_interventions : "task_id"
    attempts o|--o{ owner_interventions : "attempt_id, task_id"
    tasks ||--o{ ops_records : "task_id, project_id"
    attempts o|--o{ ops_records : "attempt_id, task_id"
    factory_reports ||--o{ factory_report_traps : "report_id"
    factory_reports ||--o{ factory_improvements : "report_id"
    tasks ||--o| factory_improvements : "task_id, project_id"
    factory_reports ||--o{ factory_report_effects : "report_id"
    factory_improvements ||--o{ factory_report_effects : "task_id"
    tasks ||--o{ failure_causes : "task_id, project_id"
    attempts o|--o{ failure_causes : "attempt_id, task_id"
    attempt_steps o|--o{ failure_causes : "step_id"
    discussion_messages o|--o{ failure_causes : "task_id, message_id"
    tasks ||--o{ owner_waits : "task_id"
    attempts o|--o{ owner_waits : "attempt_id, task_id"
    attempts o|--o{ events : "attempt_id, task_id"
    tasks o|--o{ events : "task_id, project_id"
    projects ||--o{ events : "project_id"
    events ||--o| repair_rounds : "event_id"
    attempt_steps ||--o| direction_calls : "step_id"
    attempts ||--o{ direction_calls : "attempt_id, task_id"
    attempts ||--o{ attempt_output : "attempt_id"
    attempts ||--o| attempt_output_usage : "attempt_id"
    attempt_output ||--o| repair_round_output : "attempt_id, sequence"
    repair_rounds ||--o| repair_round_output : "event_id"
    attempts ||--o| output_pruning : "attempt_id"
    attempts ||--o| output_pruning_progress : "attempt_id"
    attempts ||--o| evidence_cleanup_admissions : "attempt_id"
    attempts ||--o{ artifacts : "attempt_id"
    attempts ||--o{ artifact_reservations : "attempt_id"
    artifacts ||--o{ artifact_observations : "artifact_id"
    artifacts ||--o{ artifact_compaction_hashes : "artifact_id"
    attempts ||--o{ evidence_collections : "attempt_id"
    evidence_collections ||--o{ evidence_manifest : "collection_id"
```

## Table definitions

Every column, PK, FK, unique constraint, and explicit index is listed. Integer PKs are non-null.

### acceptance_criteria

Ordered, nonblank acceptance criteria attached to an exact revision; ordinal is positive.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `ordinal` | INTEGER | no | Positive order within its parent. |
| `description` | TEXT | no | Required observable outcome, not a command. |

- PK `(task_id, revision, ordinal)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.

### ai_sessions

Durable provider chat identity, independent of attempts and worker processes. Compatible retries may reuse a session; different roles have separate sessions. A project planning session need not belong to a task.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | yes | Task scope; NULL for project-wide planning. |
| `role` | TEXT | no | planning, execution, review, validation, remediation. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `provider_scope` | TEXT | no | Nonsecret provider account/workspace namespace. |
| `provider_session_id` | TEXT | yes | Opaque resumable provider session ID; NULL until assigned. |
| `state` | TEXT | no | open, closed, unavailable. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `last_used_at_ms` | INTEGER | no | Last use time, not before creation. |

- PK `(id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ix_sessions_task`: `INDEX ix_sessions_task ON ai_sessions(task_id, project_id)`.
- UQ `(id, project_id, task_id, role, provider)`.
- UQ `(id, project_id, provider)`.
- UQ `(provider, provider_scope, provider_session_id)`.

### artifact_compaction_hashes

Hash checkpoints for the legacy artifact currently being compacted and its candidate sources. Each pass opens the named files again and matches their inode and timestamps before reusing progress.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `artifact_id` | INTEGER | no | Retained file being verified. |
| `identity` | TEXT | no | Device, inode, size, modification time, and change time. |
| `bytes_read` | INTEGER | no | Nonnegative verified byte offset. |
| `hash_state` | BLOB | no | SHA-256 state at a block boundary or the finished digest at EOF. |
| `source_after_id` | INTEGER | no | Last rejected source ID for this target, or zero when starting a search. |

- PK `(artifact_id)`.
- FK `(artifact_id)` → `artifacts(id)`.

### artifact_observations

Another step in the same attempt that produced an identical named artifact. Readers
can resolve the shared artifact from the producing step and its source tree.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `relative_path` | TEXT | no | Publication path for this observation. |
| `artifact_id` | INTEGER | no | Original retained artifact ID. |
| `source_tree` | TEXT | no | Source tree at the repeated publication. |

- PK `(relative_path)`.
- FK `(artifact_id)` → `artifacts(id)`.
- Index `ix_artifact_observations_id` by artifact and source tree.

### artifact_reservations

Reservations account for bytes before publication. Recovery finishes complete copies with
their original source tree, or removes partial copies and releases the budget.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable reservation ID. |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `name` | TEXT | no | Artifact name. |
| `media_type` | TEXT | no | Detected content type. |
| `relative_path` | TEXT | no | Final path in instance storage. |
| `size_bytes` | INTEGER | no | Reserved byte count. |
| `checksum_sha256` | TEXT | no | Checksum of intended bytes. |
| `source_tree` | TEXT | no | Source tree when the worker or check ended. |
| `created_at_ms` | INTEGER | no | Reservation time. |
| `shared` | INTEGER | no | 1 when only path and bookkeeping allocation are reserved. |

- PK `(id)`.
- FK `(attempt_id)` → `attempts(id)`.
- Index `ix_artifact_reservations_attempt`: `INDEX ix_artifact_reservations_attempt ON artifact_reservations(attempt_id)`.
- UQ `(relative_path)`.

### artifacts

Retained files outside SQLite, owned by an attempt. Paths are unique within the
instance evidence root and may hard-link identical read-only content across projects.
Commands validate containment and reject traversal and symlink escapes. Pruning
unlinks one path and retains its metadata.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `name` | TEXT | no | Nonblank name. |
| `media_type` | TEXT | no | Nonblank content type. |
| `relative_path` | TEXT | no | Path under the instance artifact root, never the project root. |
| `size_bytes` | INTEGER | no | Nonnegative retained byte count. |
| `checksum_sha256` | TEXT | yes | SHA-256 digest of retained bytes; NULL when not recorded. |
| `source_tree` | TEXT | yes | Git tree fingerprint of the completed worker or check turn; NULL when not recorded. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `pruning_requested_at_ms` | INTEGER | yes | Durable cleanup intent; NULL until selected. Retry reconciles interrupted deletion. |
| `pruned_at_ms` | INTEGER | yes | Deletion time; NULL while retained. |
| `needs_compaction` | INTEGER | no | 1 for legacy rows that are still pending compaction. |

- PK `(id)`.
- FK `(attempt_id)` → `attempts(id)`.
- Index `ix_artifacts_attempt`: `INDEX ix_artifacts_attempt ON artifacts(attempt_id, id)`.
- Index `ix_artifacts_content` by checksum, size, compaction status and ID for retained link sources.
- Index `ix_artifacts_compaction` by ID for pending legacy rows.
- UQ `(relative_path)`.

### attempt_delivery

Pinned Git destination and durable preparation, checkpoint, integration, push and PR intent.
A push intent is reconciled before another integration; proof resets commit atomically with
rebase completion. Terminal attempt handoffs are claimed once by an authorized successor.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `mode` | TEXT | no | local, direct, or pr. |
| `remote` | TEXT | no | Pinned Git remote name. |
| `destination_url` | TEXT | no | Pinned fetch/push destination; empty for local. |
| `base_branch` | TEXT | no | Remote base branch. |
| `branch` | TEXT | yes | Owned PR branch; NULL in other modes. |
| `stage` | TEXT | no | preparing, work, checkpointing, checkpointed, integrating, verified, pushed, pr_ready. |
| `checkpoint_head` | TEXT | yes | Expected checkpoint or pre-commit intent OID. |
| `fetched_base` | TEXT | yes | Remote integration target OID. |
| `pushed_head` | TEXT | yes | Confirmed remote OID for direct or PR delivery. |
| `pr_url` | TEXT | yes | Reconciled pull request URL. |
| `pending_head` | TEXT | yes | Intended push OID, retained until remote acknowledgment. |
| `pending_tip` | TEXT | yes | Expected remote tip for that push; empty means absent. |
| `handoff_target` | INTEGER | yes | Task authorized to inherit delivery after a terminal attempt. |
| `handoff_claimed_by` | INTEGER | yes | Successor that claimed this handoff. |
| `repair_origin_task` | INTEGER | yes | Original task whose repair-round count follows this handoff. |
| `sync_cycles` | INTEGER | no | Distinct remote integration targets reserved, bounded at six; retained across resume and automatic handoffs. |
| `restart_sync` | INTEGER | no | Stop, Mark done or an edit while stopped authorizes the successor to start a fresh synchronization batch. |
| `retargeted` | INTEGER | no | Checkpoint adoption pending after destination settings changed; cleared only after the new local delivery branch is established, before checks or repair resume. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.
- FK `(handoff_target)` → `tasks(id)`.
- FK `(handoff_claimed_by)` → `attempts(id)`.
- FK `(repair_origin_task)` → `tasks(id)`.

### attempt_output

Ordered output chunks, not one row per character. Writer assigns a positive monotonic sequence per attempt and batches chunks in short transactions.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `sequence` | INTEGER | no | Positive per-attempt output cursor. |
| `stream` | TEXT | no | stdout, stderr, system. |
| `recorded_at_ms` | INTEGER | no | Chunk capture time. |
| `content` | TEXT | no | Text chunk; no structured entity dump. |

- PK `(attempt_id, sequence)`.
- FK `(attempt_id)` → `attempts(id)`.

### attempt_output_usage

Persisted output bytes and row counts for admission and the storage preview. Every attempt
has a row: new attempts start at zero, and attempts recorded before the counters existed are
backfilled from their retained output once when storage opens. SQLite triggers then maintain
the counts in the same transaction as every output insert, delete or content change,
including retention cleanup and empty output rows.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `bytes` | INTEGER | no | Nonnegative UTF-8 content bytes retained for this attempt. |
| `rows` | INTEGER | no | Nonnegative retained output rows, including empty rows. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### attempt_progress

Durable phase within one attempt. Initial implementation is round zero; at most ten repair rounds follow. Pause, rate waits and resume retain this row and the current evidence. Automatic revision/prerequisite handoffs carry the original task’s round count; only a successfully applied replan authorizes the successor worker. A changed source tree invalidates stale proof before review/validation or checkpointing. Findings do not close the attempt or consume another coding attempt. After every worker fix, current check/review/validation evidence is regenerated. Minor and deferred findings never block; when blockers remain after round ten, or checks keep failing, the remediator takes over in the same attempt, and its own fix is checked without another review.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `repair_round` | INTEGER | no | Zero for implementation, then 1 through 10. |
| `phase` | TEXT | no | baseline (checks on the clean starting commit), implement, judge, replanned, fix, integrate, check, review, validate, verify_fix, decide, final_judge, complete. judge is the remediator's turn, validate the final judge, and verify_fix the supervisor's checks on the remediator's own fix. decide and final_judge are written only by earlier versions and read back as validate and judge. |
| `context` | TEXT | no | Current findings and authorized repair plan. |
| `evidence` | TEXT | no | Current round's assessments and durable transcript references. |
| `verified_tree` | TEXT | no | Git tree fingerprint binding the retained proof to source content. |
| `verified_environment` | TEXT | no | Retained, no longer used: always empty on new rows. |
| `reset_fresh` | INTEGER | no | Unused; always 0. Kept because V1 reconciliation cannot drop columns. |
| `repeat_check_plan` | TEXT | yes | Active series inputs, including the source tree, review base, required run count and ordered check definitions with effective timeouts. NULL when no series is active. |
| `repeat_check_after_step` | INTEGER | no | Step ID immediately preceding the series within the attempt, or 0 if there was no preceding step. Used with the active plan to resume interrupted verification. |
| `why` | TEXT | no | Supervisor explanation for remediation, delivery, or another workflow transition. Model-written repair summaries are stored in `repair_rounds`. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### attempt_scratch_peaks

The most managed scratch any one worker of an attempt used, as its guardian measured it; the high-water mark of a successful attempt comes from it.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Attempt. |
| `bytes` | INTEGER | no | Largest byte use. |
| `entries` | INTEGER | no | Largest entry count. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### attempt_steps

Ordered phases inside an attempt. A completed assessment requesting fixes has state changes_requested; its provider call succeeded. Unmet criterion evidence uses needs_work, not a failed task. AI phases record session/provider/model and optional effort; tool checks record command context. Terminal steps require a finish time except when orphan settlement interrupts a step after the supervisor dies. The two composite parent keys enforce exact revision/project references in criterion_results and model_calls; attempt_id/ordinal enforces phase order.

Check counts come from complete project-owned reports in [the reporting contract](REPORTING.md). An exit-only check or a report without complete counts stores NULL for all three counts. Historical tallies remain visible. Within a project, reuse requires the verified Git tree, command, working directory, and report requirement to match. A versioned report also requires the same check identity. The latest completed run for the source, command and directory must have passed, exited zero, recorded a protocol-aware result, and have its transcript retained. A reused check step copies the report, counts and exit code and records the original run in `reused_from_step_id`. Review and validation see the current report and counts and the protocol-aware counts from the checkpoint matching the attempt's base commit. Drops, increases in skipped tests, or missing counts after a counted checkpoint are advisories.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `ordinal` | INTEGER | no | Positive order within its parent. |
| `role` | TEXT | no | execution, check, review, validation, remediation. |
| `state` | TEXT | no | running, succeeded, failed, interrupted, skipped. |
| `session_id` | INTEGER | yes | Required for AI phases, absent for checks. |
| `provider` | TEXT | yes | Actual AI provider; absent for checks. |
| `model` | TEXT | yes | Actual AI model; absent for checks. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting, not an invented sentinel. |
| `invocation` | TEXT | yes | start, resume, nudge; absent for checks. |
| `project_check_id` | INTEGER | yes | Configured tool check, if applicable; actual command is also snapshotted. |
| `check_name` | TEXT | yes | Check name snapshot for exact definition matching; NULL for historical V1 rows or AI phases. |
| `command` | TEXT | yes | Shell command executed by the supervisor. |
| `working_directory` | TEXT | yes | Working directory relative to the project root; validated by runner. |
| `timeout_ms` | INTEGER | yes | Effective execution timeout, including an attempt-specific grant. |
| `source_tree` | TEXT | yes | Git tree fingerprint used to match a check result or identify the inputs of a timed-out check. |
| `environment_fingerprint` | TEXT | yes | Retained, no longer used: NULL on new steps. |
| `reused_from_step_id` | INTEGER | yes | Source check step whose passing result was reused; NULL for actual runs and AI phases. |
| `workflow_phase` | TEXT | yes | Workflow phase captured when the step is recorded. A supervisor repair records `fix`. NULL when no phase was recorded. |
| `workflow_event_id` | INTEGER | yes | Progress or recheck event in this attempt in effect when the step started. NULL when unavailable. |
| `repeat_check_after_step` | INTEGER | yes | Series boundary copied from attempt progress on launch. Together with the attempt ID it identifies the series. NULL for steps outside a repeat series. |
| `repeat_check_run` | INTEGER | yes | One-based number of the full-suite run within the series. Both series fields are present only for fresh check executions. |
| `exit_code` | INTEGER | yes | Tool exit status; NULL if no exit was observed. |
| `report_required` | INTEGER | no | Whether this invocation requires a complete version 1 project report. |
| `check_report` | TEXT | yes | Structured project report and protocol errors. NULL for historical, interrupted or unlaunched checks. |
| `passed_count` | INTEGER | yes | Nonnegative passed test count parsed from the check transcript; NULL when no supported summary was found. |
| `failed_count` | INTEGER | yes | Nonnegative failed test count, stored with passed and ignored counts. |
| `ignored_count` | INTEGER | yes | Nonnegative ignored test count, stored with passed and failed counts. |
| `started_at_ms` | INTEGER | no | Start time. |
| `finished_at_ms` | INTEGER | yes | Finish time. NULL while running or when orphan settlement interrupts the step after the supervisor dies and the end time is unknown. |
| `report` | TEXT | yes | Human-readable summary/evidence; not a serialized entity. |
| `final_question` | TEXT | yes | The owner question a remediator turn decided to ask. The turn completed with a decision, so the task counts as remediated, but it does not count against the remediator's three turns. |
| `repair_summary` | TEXT | yes | The reviewer's explanation of the blockers in a review step with state changes_requested. |
| `ktask_version` | TEXT | yes | The ktask release that recorded the step: the one that ran it, or that reused an earlier check result. NULL on steps older than the column. |
| `prompt_hash` | TEXT | yes | SHA-256 of an AI turn's prompt template: the supervisor's rules for the role and the category or lens template before task content, evidence, paths and limits are filled in. Notes that depend on the run's state are not part of it. NULL for checks and for steps older than the column. |
| `brief_version` | INTEGER | yes | Version of the task brief in an AI turn's prompt; 0 when there was none. NULL for checks and for steps older than the column. |

- PK `(id)`.
- FK `(project_check_id, project_id)` → `project_checks(id, project_id)`.
- FK `(reused_from_step_id)` → `attempt_steps(id)`.
- FK `(session_id, project_id, task_id, role, provider)` → `ai_sessions(id, project_id, task_id, role, provider)`.
- FK `(attempt_id, project_id, task_id, revision)` → `attempts(id, project_id, task_id, revision)`.
- Index `ix_steps_check`: `INDEX ix_steps_check ON attempt_steps(project_check_id)`.
- Index `ix_steps_check_source`: `INDEX ix_steps_check_source ON attempt_steps(project_id, source_tree, command, working_directory, id DESC) WHERE role='check' AND reused_from_step_id IS NULL AND state IN ('succeeded','failed')`.
- Index `ix_steps_remediated_task`: `INDEX ix_steps_remediated_task ON attempt_steps(task_id, session_id) WHERE role='remediation' AND state='succeeded'`.
- Index `ix_steps_repeat_check`: `INDEX ix_steps_repeat_check ON attempt_steps(attempt_id, repeat_check_after_step, id) WHERE repeat_check_run IS NOT NULL`.
- Index `ix_steps_session`: `INDEX ix_steps_session ON attempt_steps(session_id)`.
- UQ `(id, task_id, revision)`.
- UQ `(id, project_id, task_id, revision)`.
- UQ `(attempt_id, ordinal)`.

### attempts

One execution against an exact revision; retry creates another row. This is the sole source of running/paused/waiting/failed status. One live attempt per task and one running attempt per project. Terminal attempts require finish time/outcome; failures/interruption also require a category. Waiting requires a reason and start time.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `number` | INTEGER | no | Positive attempt number unique per task. |
| `state` | TEXT | no | running, paused, waiting, succeeded, failed, interrupted, cancelled. |
| `execution_token` | TEXT | no | Unique invocation/fencing token for worker callbacks. |
| `started_at_ms` | INTEGER | no | Start time. |
| `finished_at_ms` | INTEGER | yes | Finish time; NULL while active. |
| `active_ms` | INTEGER | no | Accumulated active duration, nonnegative; default 0. |
| `supervisor_repair_prompt` | TEXT | yes | Authorized supervisor repair plan awaiting the worker. A pause retains it for the same attempt. |
| `rate_waits` | INTEGER | no | Rate-limit waits since the last completed provider turn, capped at three; sets the backoff. |
| `wait_reason` | TEXT | yes | rate_limit, provider_unavailable; required only while waiting. |
| `waiting_since_ms` | INTEGER | yes | Start of the current wait; required only while waiting. |
| `resume_at_ms` | INTEGER | yes | Earliest resume time for a timed wait; NULL means no scheduled time. |
| `outcome` | TEXT | yes | Nonblank terminal attempt outcome. |
| `failure_category` | TEXT | yes | rate_limit, timeout, check_timeout, transport, configuration, environment, protocol, check, review, validation, agent, interrupted, unknown. |
| `base_commit` | TEXT | yes | Checkout commit before this attempt, if available. |
| `head_commit` | TEXT | yes | Resulting commit, if available. |
| `report` | TEXT | yes | Human-readable summary/evidence; not a serialized entity. |
| `observer_handoff` | TEXT | yes | Supervisor disposition recorded with settlement. A second opinion uses `reconsider`, or `reconsider_before_workflow` when a delivery operation blocks verification from starting. Recoverable transport uses `retry_transport`. Final verdicts use `final`. Other workflows retain ownership. NULL identifies earlier rows. |
| `observer_blocker` | TEXT | yes | SHA-256 of the original blocker identity before remediation commentary. |

- PK `(id)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- Index `ix_attempts_revision`: `INDEX ix_attempts_revision ON attempts(task_id, revision)`.
- Index `ix_attempts_project`: `INDEX ix_attempts_project ON attempts(project_id, id)`.
- Index `ux_running_attempt_project`: `UNIQUE INDEX ux_running_attempt_project ON attempts(project_id) WHERE state = 'running'`.
- Index `ux_live_attempt_task`: `UNIQUE INDEX ux_live_attempt_task ON attempts(task_id) WHERE state IN ('running', 'paused', 'waiting')`.
- UQ `(id, project_id, task_id, revision)`.
- UQ `(id, task_id)`.
- UQ `(task_id, number)`.
- UQ `(execution_token)`.

### category_snapshots

A work category exactly as a revision pinned it: the resolved name, the layer it came from, whether project checks gate the work and the four role templates. Identical categories share one row (`digest` is the SHA-256 of those fields), so a long queue stores each distinct set of templates once. Rows are never updated or deleted.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `digest` | TEXT | no | Unique 64-character hex SHA-256 of the name, scope, checks choice and templates. |
| `name` | TEXT | no | Category name as resolved when the revision was defined. |
| `scope` | TEXT | no | built_in, user or project: the layer the category came from. |
| `run_checks` | INTEGER | no | 1 when the project's checks gate this work (baseline check and check step); 0 for work judged only on its deliverables. |
| `execution_template` | TEXT | no | Nonblank execution template with its placeholders. |
| `review_template` | TEXT | no | Nonblank review template. |
| `validation_template` | TEXT | no | Nonblank validation template. |
| `remediation_template` | TEXT | no | Nonblank template for the remediator and repair turns. |
| `created_at_ms` | INTEGER | no | Time of the first pin. |

- PK `(id)`.
- UQ `(digest)`.

### check_timeouts

A timed-out supervisor check keeps its step and transcript. This row persists remediation across pause and resume. An extension changes the effective limit for the check in the attempt that owns the step.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `step_id` | INTEGER | no | Timed-out check step. |
| `output_start` | INTEGER | no | Exclusive starting sequence in the attempt output. |
| `output_end` | INTEGER | no | Inclusive ending sequence. The sequence range can recreate an interrupted transcript publication. |
| `decision` | TEXT | yes | repair, reconsider, extend or escalate. NULL while the initial diagnosis is pending. |
| `reason` | TEXT | yes | Reason recorded by remediation. |
| `extension_ms` | INTEGER | yes | New effective timeout for an extend decision. |

- PK `(step_id)`.
- FK `(step_id)` → `attempt_steps(id)`.

### criterion_results

A step's verdict and evidence for one criterion of the same revision. Terminal verdicts require nonblank evidence.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `step_id` | INTEGER | no | Step producing this verdict. |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `criterion_ordinal` | INTEGER | no | Exact acceptance criterion ordinal. |
| `state` | TEXT | no | running, passed, failed, skipped. |
| `evidence` | TEXT | yes | Observed result; mandatory for terminal verdicts. |

- PK `(step_id, criterion_ordinal)`.
- FK `(task_id, revision, criterion_ordinal)` → `acceptance_criteria(task_id, revision, ordinal)`.
- FK `(step_id, task_id, revision)` → `attempt_steps(id, task_id, revision)`.
- Index `ix_criteria_results_definition`: `INDEX ix_criteria_results_definition ON criterion_results(task_id, revision, criterion_ordinal)`.

### default_models

The user-wide model defaults, the lowest layer of role resolution. Every project inherits them below its selected profile and its own `project_models` overrides.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `role` | TEXT | no | planning, execution, review, validation, remediation, and ops. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `model` | TEXT | no | Explicit model identifier. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting. |

- PK `(role)`.

### discussion_messages

Append-only plain messages in ID order within a topic. The author's role (owner, planner,
worker, reviewer, judge, remediator, ops or ktask) is derived from `author_kind` and `author`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable message ID. |
| `task_id` | INTEGER | no | Owning task. |
| `topic_id` | INTEGER | no | Topic containing the message. |
| `revision` | INTEGER | no | Applicable task revision. |
| `author_kind` | TEXT | no | human or ai. |
| `author` | TEXT | no | Nonblank author attribution. |
| `body` | TEXT | no | Nonblank message text. |
| `created_at_ms` | INTEGER | no | Posting time. |

- PK `(id)`.
- FK `(task_id, topic_id)` → `discussion_topics(task_id, id)` ON DELETE CASCADE.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- UQ `(task_id, id)`.
- Index `ix_discussion_messages_topic` on `(topic_id, id)`.
- Partial index `ix_discussion_ai_messages` on `(task_id, id)` for AI messages.

### discussion_reads

Printing the whole discussion advances the owner's task-wide read position through the last AI
message in that snapshot. A message is new when it is above both the task and topic positions.
A missing position starts at zero. Neither position can move backwards.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Task whose discussion the owner read. |
| `seen_message_id` | INTEGER | no | Highest acknowledged AI message ID. |

- PK `(task_id)`.
- FK `(task_id)` → `tasks(id)` ON DELETE CASCADE.

### discussion_topic_reads

Opening a topic in the TUI advances its read position through the latest displayed AI message.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `topic_id` | INTEGER | no | Topic the owner opened. |
| `seen_message_id` | INTEGER | no | Highest acknowledged AI message ID in this topic. |

- PK `(topic_id)`.
- FK `(topic_id)` → `discussion_topics(id)` ON DELETE CASCADE.

### discussion_topics

Independent threads attached to a task.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable topic ID. |
| `task_id` | INTEGER | no | Owning task. |
| `title` | TEXT | no | Nonblank topic title. |

- PK `(id)`.
- FK `(task_id)` → `tasks(id)` ON DELETE CASCADE.
- UQ `(task_id, id)`.
- Index `ix_discussion_topics_task` on `(task_id, id)`.

### decision_reviews

The commit through which queue review has read `AGENTS.md` and `docs/USECASES.md`. A later
commit to either that ktask did not make is checked by the next review; with no row, by the
latest 20. The row moves only when a review that was given those commits is published.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose repository was read. |
| `commit_oid` | TEXT | no | Full object ID of the head that review saw. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)` ON DELETE CASCADE.

### reversal_checks

The planner's check of a revision against earlier decisions. Every written revision starts
`due`; one repeating the title, goal and criteria of a checked revision carries its verdict.
The verdict, its evidence and the revision it writes or the question it asks are committed in
one transaction, only while the task and its brief are what the planner read. An interrupted
check leaves the row `due`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Task whose revision is checked. |
| `revision` | INTEGER | no | The checked revision. |
| `verdict` | TEXT | no | `due`, `clear`, `intended`, `mistake`, `undecidable`, or `unavailable` (the planner could not answer; the next start tries again). |
| `evidence` | TEXT | yes | Why; NULL exactly for `due` and `clear`. |
| `planner` | TEXT | yes | AI planner attribution; NULL exactly for `due`. |
| `brief_version` | INTEGER | yes | Version of the task brief the planner read; NULL when there was none. |

- PK `(task_id, revision)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)` ON DELETE CASCADE.

### superseded_knowledge

Knowledge entries an intended change of direction supersedes. Accepting work whose revision
still carries the named criterion archives them in the same transaction.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Task that changes the direction. |
| `entry_id` | TEXT | no | Knowledge entry stating the old behaviour. |
| `criterion` | TEXT | no | The propagation criterion that names it. |

- PK `(task_id, entry_id)`.
- FK `(task_id)` → `tasks(id)` ON DELETE CASCADE.

### draft_preparations

The planner's latest review outcome for an exact revision. A revision it wrote or returned
the task to carries the outcome itself. A kept, merged or rejection-proposed draft still
waits for the owner. A later review of the same revision replaces the row; Activity keeps
every outcome.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Task that was reviewed. |
| `revision` | INTEGER | no | Revision that carries the outcome. |
| `decision` | TEXT | no | `approve`, `keep`, `revise`, `return`, `merge`, or `propose_rejection`. |
| `reason` | TEXT | no | Nonblank explanation of the decision. |
| `merge_task_id` | INTEGER | yes | Required for a merge and must identify a different task. |
| `planner` | TEXT | no | Nonblank AI planner attribution. |
| `brief_version` | INTEGER | yes | Version of the task brief the planner read; NULL when there was none. |

- PK `(task_id, revision)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)` ON DELETE CASCADE.
- FK `(merge_task_id)` → `tasks(id)`.

### escalations

One question a task asks its owner: the discussion message that states it, and the draft
revision it returned the task to. It is open only while that revision is the task's pending
draft, so the planner's revision, Approve, Edit, Reject or closing the task all end it.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `message_id` | INTEGER | no | The message that asks. |
| `task_id` | INTEGER | no | Task that asks. |
| `revision` | INTEGER | no | Draft revision the task returned to. |
| `question` | TEXT | no | The one nonblank sentence shown in the header and Current. |
| `setup_problem` | TEXT | yes | Project setup problem asked about, so no other task runs into it and asks again. |
| `failed_reply_id` | INTEGER | yes | Newest owner reply the planner could not act on. |
| `note` | TEXT | yes | Why it could not; set exactly with `failed_reply_id`. |

- PK `(message_id)`.
- FK `(task_id, message_id)` → `discussion_messages(task_id, id)` ON DELETE CASCADE.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- Index `ix_escalations_task` on `(task_id, revision)`.

### events

Append-only command/runner audit and activity feed. Task and attempt are optional, but an attempt requires its matching task. Commands append events atomically with state changes.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | yes | Optional task context in this project. |
| `attempt_id` | INTEGER | yes | Optional attempt of that task. |
| `occurred_at_ms` | INTEGER | no | Event time. |
| `kind` | TEXT | no | Namespaced event type, e.g. task.override. |
| `level` | TEXT | no | info, warning, error. |
| `message` | TEXT | no | Nonblank readable event detail. |
| `workflow_key` | TEXT | yes | Stable phase for a workflow progress event, source stage for a recheck, or the maintenance command recorded before execution by `cache_maintenance.started`. On a versioned `dependency.requested` event, this is the byte offset of the stage and failure in the message. Orphan settlement records `orphaned` on `attempt.paused` and `attempt.waiting` events. Worktree verification stays pending for the task until `cache_maintenance.checked` records that the worktree is clean. |

- PK `(id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ix_events_attempt`: `INDEX ix_events_attempt ON events(attempt_id, id)`.
- Index `ix_events_task`: `INDEX ix_events_task ON events(task_id, id)`.
- Index `ix_events_project`: `INDEX ix_events_project ON events(project_id, id)`.

### evidence_collections

One worker's deliberate evidence. A `collecting` row keeps the artifact directory outside the deleted scratch until it is archived, so an interrupted pass is finished from it; `truncated` means files were left out and are listed in evidence_manifest.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `relative_prefix` | TEXT | no | Evidence folder of the step under the state root. |
| `source_path` | BLOB | no | Retained artifact directory while collecting. |
| `source_tree` | TEXT | no | Source tree when the worker ended. |
| `state` | TEXT | no | collecting, complete or truncated. |
| `total_files` | INTEGER | no | Entries the worker left. |
| `total_bytes` | INTEGER | no | Their bytes. |
| `archived_files` | INTEGER | no | Entries archived. |
| `archived_bytes` | INTEGER | no | Bytes archived. |
| `note` | TEXT | yes | Why entries were left out. |

- PK `(id)`.
- FK `(attempt_id)` → `attempts(id)`.
- Index `ix_evidence_collections_attempt`: `INDEX ix_evidence_collections_attempt ON evidence_collections(attempt_id, id)`.

### evidence_manifest

Every file of a truncated collection, archived or not. Retention keeps it with the task history.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `collection_id` | INTEGER | no | Truncated collection. |
| `ordinal` | INTEGER | no | Position in archive order. |
| `name` | TEXT | no | File name. |
| `size_bytes` | INTEGER | no | File size. |
| `checksum_sha256` | TEXT | yes | SHA-256; NULL when the entry is not a readable regular file. |
| `omitted` | TEXT | yes | Why it was not archived; NULL when it was. |

- PK `(collection_id, ordinal)`.
- FK `(collection_id)` → `evidence_collections(id)`.

### evidence_pins

Rows left by the former interactive remediation, which pinned failure evidence while a
judge read it; nothing creates pins now, and retention retires the remaining ones.
Pins defer project cleanup even after the failed task is resolved. Owner and guardian
locks live under `evidence-pins/` in the database state root. The guardian reservation
is written before spawn and stays nonempty until descendants have been reaped.
Preview and both cleanup rechecks recover a pin only when both locks are idle and
its guardian marker is empty and persisted directory/lock inode identities match.
Missing or substituted guards fail closed; recovery never recreates a guard as proof
of idleness. A durable `evidence-pins.identity` file binds orphan cleanup to the
original directory even when no pin rows remain; unknown directories are not swept. Descriptor-relative, no-follow opens keep recovery in its original state
root. The provider uses the original guardian descriptor, and release uses a database
connection opened and checked before launch. Abnormal guardian exits retain evidence
without PID or timeout inference. Completed pins remove their lock files after commit;
recovery also removes idle orphan files left by interrupted creation or retirement.

| Column | Type | Nullable | Meaning |
| --- | --- | --- | --- |
| `id` | TEXT | no | Random 32-character lowercase hexadecimal ownership key |
| `project_id` | INTEGER | no | Project whose evidence is protected |
| `directory_identity` | TEXT | no | Original guard directory device and inode |
| `owner_identity` | TEXT | no | Original owner lock device and inode |
| `guardian_identity` | TEXT | no | Original guardian lock device and inode |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ix_evidence_pins_project`: `INDEX ix_evidence_pins_project ON evidence_pins(project_id)`.

### evidence_sweep

Cursor for bounded cleanup of empty evidence directories belonging to eligible closed
attempts. A missing row starts at attempt 0; a completed pass waits for an eligibility
change or new attempt instead of repeatedly traversing protected history. Task closure,
reservation release, cleanup admission, and retention-policy changes mark an active pass
dirty so the next apply restarts at the oldest attempt. A completed pass records the next
closed-attempt age deadline and restarts when that deadline arrives. Each instance stores its own cursor
in its own database.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose closed attempts are being swept. |
| `last_attempt_id` | INTEGER | no | Last examined attempt ID; 0 starts a new pass. |
| `active_attempt_id` | INTEGER | no | Attempt whose step and artifact parents are being processed. |
| `last_step_id` | INTEGER | no | Last examined step within the active attempt. |
| `last_artifact_id` | INTEGER | no | Last examined artifact parent within the active attempt. |
| `dirty` | INTEGER | no | Eligibility changed during a bounded pass; restart at attempt 0 on the next apply. |
| `complete` | INTEGER | no | The current pass reached the end and need not restart without a change. |
| `pressure` | INTEGER | no | Whether the launch reserve was reached when the pass ran. Pressure never widens eligibility; it only restarts the cursor. |
| `next_eligible_at_ms` | INTEGER | no | Earliest future closed-attempt age deadline; 0 if none. A completed sweep restarts when this time arrives. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.
- Triggers on task closure, reservation release, cleanup admission, and retention-policy changes mark the cursor dirty.

### instance_runner_log_baselines

Per-project runner-segment measurements used with the shared SQLite/root baseline.
Housekeeping stats only its own two log segments; alternating projects cannot
charge unchanged segments again. Rotation and shrinkage update the measured baseline.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose runner segments were measured. |
| `bytes` | INTEGER | no | Last measured physical allocation of that project's runner segments. |
| `files` | INTEGER | no | Last measured number of that project's runner segments. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### evidence_cleanup_admissions

An attempt admitted to file, output, or directory cleanup remains eligible for
empty-directory removal if the retention policy is increased mid-cleanup. The row
is removed when its attempt directory is gone.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Attempt admitted to cleanup. |
| `admitted_at_ms` | INTEGER | no | Time of admission. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### execution_sessions

One project-scoped execution intent. Run opens a queue session. A waiting queue resumes
after an authorized intervention. Completing marked work consumes the task marker and records
the stop in the transaction that closes the task. When a different task already owns the
current work, attempt admission and observer launches may continue only that task while it
remains current. The stop revokes observer claims once this continuation ends or if none
was allowed. A pending pause retains its state and reason. An explicit Run opens a new session
and clears the stop.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `generation` | INTEGER | no | Increments on each explicit Run. |
| `state` | TEXT | no | running, waiting, resume_requested, paused, stopped, completed. |
| `reason` | TEXT | no | Durable reason for the current scheduler state. |
| `updated_at_ms` | INTEGER | no | Last state change time. |
| `observer_enabled` | INTEGER | yes | Whether this project has a queue run the owner wants to continue. NULL derives intent from earlier session state. |
| `stopped_after_task` | INTEGER | yes | Completed task that triggered the admission stop. An explicit Run clears it. |
| `completion_continuation_task` | INTEGER | yes | Current task allowed to continue after the stop was recorded. Cleared when the continuation ends or an explicit Run starts. |
| `observer_key` | TEXT | yes | Identity of the most recent observer launch claim. |
| `observer_claimed_at_ms` | INTEGER | yes | Time of the most recent observer launch reservation. |
| `observer_retry_at_ms` | INTEGER | yes | Earliest next retry of a transient failure. |
| `observer_diagnosis_key` | TEXT | yes | Task, revision and evidence binding for the second opinion. |
| `observer_plan` | TEXT | yes | Unconsumed observer repair plan. |
| `observer_repair_key` | TEXT | yes | Identity of the pending repair. It enters shared repair history when the attempt adopts the plan. |
| `observer_repair_before_workflow` | INTEGER | yes | Whether the pending repair must run before delivery preparation or reconciliation. NULL allows an older pending plan to infer its route from the delivery stage. |
| `observer_plan_task` | INTEGER | yes | Task to which the observer plan belongs. |
| `observer_plan_revision` | INTEGER | yes | Revision against which the plan was judged. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.
- FK `(stopped_after_task)` → `tasks(id)`.
- FK `(completion_continuation_task)` → `tasks(id)`.

### launch_storage_pauses

The last launch reserve wait recorded for a project. The offer applies while the
recorded task is current and the session generation matches. Both proposed budgets
are calculated from the current instance allocation and effective retention policy.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose execution session reached the reserve. |
| `task_id` | INTEGER | no | Task whose launch was held. |
| `generation` | INTEGER | no | Execution session generation at the pause. |
| `used_bytes` | INTEGER | no | Projected instance allocation in bytes at the pause. |
| `used_files` | INTEGER | no | Projected instance file and directory count at the pause. |
| `max_bytes` | INTEGER | no | Effective instance byte budget at the pause. |
| `max_files` | INTEGER | no | Effective instance file and directory budget at the pause. |

- PK `(project_id)`.
- FK `(project_id)` → `execution_sessions(project_id)`.
- FK `(task_id)` → `tasks(id)`.

### instance_allocation_links

Multiply linked files already counted in the current resumable allocation scan.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `device` | INTEGER | no | Device number. |
| `inode` | INTEGER | no | Inode number. |

- PK `(device, inode)`.

### instance_allocation_scan

Durable cursor for bounded automatic physical accounting. A checkpoint visits at most 64
directory entries through no-follow descriptors; the entry cookies resume after restart.
A traversal in progress is never restarted: when it completes, the claims admitted since
its base are added to the measurement, and a changed admission generation schedules the next
traversal. `complete` is 0 while traversing, 1 before guarded reconciliation, and 2 once
installed.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Singleton key, always 1. |
| `generation` | INTEGER | no | Admission generation captured before traversal; once installed, the generation it describes. |
| `revision` | INTEGER | no | Compare-and-swap revision for competing scanners. |
| `frames_json` | TEXT | no | No-follow directory stack and Linux entry cookies. |
| `bytes` | INTEGER | no | Physical bytes accumulated in this pass. |
| `files` | INTEGER | no | Files and directories accumulated in this pass. |
| `database_bytes` | INTEGER | no | SQLite allocation encountered so far. |
| `wal_bytes` | INTEGER | no | WAL allocation encountered so far. |
| `runner_log_bytes` | INTEGER | no | Runner log allocation encountered so far. |
| `evidence_bytes` | INTEGER | no | Evidence allocation encountered so far. |
| `evidence_entries` | INTEGER | no | Evidence files and directories encountered so far. |
| `directory_entries` | INTEGER | no | Directories encountered so far. |
| `entries_visited` | INTEGER | no | Bounded traversal work recorded across checkpoints. |
| `complete` | INTEGER | no | 0 traversing, 1 pending guarded reconciliation, 2 reconciled. |
| `base_bytes` | INTEGER | no | Projected bytes when traversal began, less the claims of reservations then pending; projected growth beyond it is added on installation. |
| `base_files` | INTEGER | no | Projected files when traversal began, less those pending reservations' entries. |
| `rescan` | INTEGER | no | A file was reclaimed during this walk and settlement needs a fresh pass. |

- PK `(id)`.

### instance_storage_admission

Shared conservative watermark for output and artifact admission. The single row is initialized from physical instance allocation; each accepted write advances its generation. Housekeeping lowers the watermark only to a completed measurement plus every claim admitted while it ran.
SQLite vacuum or a substantial WAL checkpoint invalidates a completed measurement so reclaimed
space can be used by a queued run. Per-project runner segments are measured against their own
baselines, including across rotation and restart.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Singleton key, always 1. |
| `projected_bytes` | INTEGER | no | Pessimistic allocated-byte projection including pending publications and SQLite/WAL growth. |
| `projected_files` | INTEGER | no | Pessimistic allocated file and directory entry projection. |
| `generation` | INTEGER | no | Monotonic admission generation for safe reconciliation. |
| `known_bytes` | INTEGER | no | Last measured allocation of fixed SQLite, WAL, legacy runner-log, lock and root entries; per-project segments have separate baselines. |
| `known_files` | INTEGER | no | Last measured file and directory count among those fixed entries. |

- PK `(id)`.

### pending_transcripts

A finished check whose transcript still has to be archived from the retained output. Its result is recorded, so a resume archives the transcript without running the check again.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `step_id` | INTEGER | no | The finished check step. |
| `attempt_id` | INTEGER | no | Its attempt. |
| `relative_path` | TEXT | no | Where the transcript belongs. |
| `source_tree` | TEXT | no | Source tree when the check ended. |
| `output_start` | INTEGER | no | Output sequence before the check. |
| `output_end` | INTEGER | no | Last output sequence of the check. |
| `reason` | TEXT | yes | Most recent refusal to publish the transcript. |
| `output_bytes` | INTEGER | yes | Exact transcript byte count. NULL until a legacy range has been measured. |
| `sizing_sequence` | INTEGER | yes | Next row to measure for a legacy transcript. NULL before sizing begins or after it completes. |
| `sizing_row_bytes` | INTEGER | no | Bytes already charged to sizing within the next row. |
| `sizing_bytes` | INTEGER | no | Payload bytes measured across legacy recovery passes. |

- PK `(step_id)`.
- FK `(step_id)` → `attempt_steps(id)`.
- FK `(attempt_id)` → `attempts(id)`.

### knowledge_catalogs

Per-project maintenance schedule and a stable identity for portable source links.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Registered project. |
| `origin` | TEXT | no | Random catalog identity, stable across project moves and renames. |
| `interval_ms` | INTEGER | no | Review interval. Zero disables scheduling. |
| `due_at_ms` | INTEGER | no | Persisted due time for the next review. |
| `source_review_only` | INTEGER | no | 1 when the next batch covers outstanding early source reviews after a completed batch. |
| `generation` | INTEGER | no | Guards applying a review against changes since its input was captured. |
| `last_error` | TEXT | yes | Reason the previous review was deferred. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)` ON DELETE CASCADE.

### knowledge_conflicts

Unordered pairs of overlapping claims that need resolution. Archived claims remain linked for history.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `first_id` | TEXT | no | Lexicographically first entry. |
| `second_id` | TEXT | no | Lexicographically second entry. |
| `reason` | TEXT | no | Why the claims conflict. |

- PK `(project_id, first_id, second_id)`.
- FK `(project_id, first_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.
- FK `(project_id, second_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.
- Index `ix_knowledge_conflict_second` on `(project_id, second_id)`.

### knowledge_entries

One reusable decision or fix, with scope and provenance preserved on import.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Destination project. |
| `id` | TEXT | no | Stable ID in this project. |
| `origin_id` | TEXT | no | ID at the source of the entry. |
| `origin` | TEXT | no | Original catalog identity. |
| `origin_project` | TEXT | no | Project name at authorship. |
| `author_kind` | TEXT | no | Human or AI. |
| `author` | TEXT | no | Person or model recorded as author. |
| `kind` | TEXT | no | Decision or fix. |
| `topic` | TEXT | no | Stable key used to detect overlapping claims. |
| `title` | TEXT | no | Search summary. |
| `applicability` | TEXT | no | Where the guidance applies. |
| `version_scope` | TEXT | no | Exact version label or empty for all. |
| `environment_scope` | TEXT | no | Exact environment label or empty for all. |
| `guidance` | TEXT | no | The decision or fix. |
| `reusable_because` | TEXT | no | Why the guidance is useful beyond one task. |
| `status` | TEXT | no | Proposed, active, conflicted or archived. |
| `created_at_ms` | INTEGER | no | Creation in the current catalog. |
| `reviewed_at_ms` | INTEGER | yes | Last scheduled review that considered the entry. |
| `source_checked_at_ms` | INTEGER | yes | Last time the scheduler reached the entry in its source rotation. |
| `source_withheld` | INTEGER | no | 1 when a lookup has already requested early review for a loss of confirmed evidence. Resets when evidence is verified again, the entry changes status, or scheduling is disabled. |
| `source_review_pending` | INTEGER | no | 1 when a lookup requested early review and a batch has yet to cover that request. Clears when that batch finishes or the withholding ends. |
| `reason` | TEXT | no | Reason for the current status. |

- PK `(project_id, id)`.
- FK `(project_id)` → `knowledge_catalogs(project_id)` ON DELETE CASCADE.
- Index `ix_knowledge_topic` on `(project_id, topic, status)`.

### knowledge_history

Attribution, rationale and linked entries for decisions, merges and source updates.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `seq` | INTEGER | no | History sequence. |
| `project_id` | INTEGER | no | Owning project. |
| `entry_id` | TEXT | no | Entry altered. |
| `occurred_at_ms` | INTEGER | no | Decision time. |
| `actor_kind` | TEXT | no | Human or AI. |
| `actor` | TEXT | no | Author of the change. |
| `action` | TEXT | no | Change recorded. |
| `reason` | TEXT | no | Reason and any cited evidence. |
| `related_id` | TEXT | yes | ID of a merged or conflicting claim. |
| `previous_wording_digest` | TEXT | yes | SHA-256 digest of the previous advice serialized as JSON. Recorded on edits that change wording. |

- PK `(seq)`.
- FK `(project_id, entry_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.
- Index `ix_knowledge_history_entry` on `(project_id, entry_id, seq)`.

### knowledge_imports

Idempotency receipts for applying portable entries to a particular project.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Destination catalog. |
| `entry_digest` | TEXT | no | SHA-256 of the canonical portable entry. |
| `entry_id` | TEXT | no | Destination entry selected by the import. |

- PK `(project_id, entry_digest)`.
- FK `(project_id)` → `knowledge_catalogs(project_id)` ON DELETE CASCADE.
- FK `(project_id, entry_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.

### knowledge_publication_exceptions

Projects explicitly excluded by the owner. Both lookup and automatic selection honor these exceptions.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `entry_id` | TEXT | no | Instance publication. |
| `project_id` | INTEGER | no | Excluded project. |

- PK `(entry_id, project_id)`.
- FK `(entry_id)` → `knowledge_publications(entry_id)` ON DELETE CASCADE.
- FK `(project_id)` → `projects(id)` ON DELETE CASCADE.

### knowledge_publications

Owner-controlled visibility for an originating knowledge entry. The entry stores its wording and sources. A publication can be restricted independently so locally valid guidance remains available. Maintenance checks publications with their owning catalog and can narrow, flag or withdraw sharing.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project holding the entry and evidence. |
| `entry_id` | TEXT | no | Stable entry ID exposed by shared lookups. |
| `status` | TEXT | no | Active, conflicted or withdrawn. |
| `role` | TEXT | no | Agent role for automatic selection, or any. |
| `category` | TEXT | no | Exact work category, or empty. |
| `keywords` | TEXT | no | Task keyword selector, or empty. |
| `reason` | TEXT | no | Private rationale for the publication status. |

- PK `(entry_id)`.
- FK `(project_id, entry_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.

### knowledge_sources

Source links retain origin and exact versions. A discussion locator resolves only in its original catalog.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project storing the claim. |
| `entry_id` | TEXT | no | Entry the source supports. |
| `origin` | TEXT | no | Source catalog identity. |
| `origin_project` | TEXT | no | Source project name when recorded. |
| `kind` | TEXT | no | File, commit or discussion. |
| `locator` | TEXT | no | Relative path, full commit ID, or task/message ID pair. |
| `fingerprint` | TEXT | no | SHA-256 of the reviewed source content. |
| `supports_guidance` | INTEGER | no | Local confirmation that this source supports the claim. |

- PK `(project_id, entry_id, origin, kind, locator, fingerprint)`.
- FK `(project_id, entry_id)` → `knowledge_entries(project_id, id)` ON DELETE CASCADE.

### lens_review_findings

The findings of one lens review, in the order the reviewer reported them. A critical finding makes the whole review critical. Every finding is advice to the final judge, which decides what blocks; none costs a repair round by itself.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Attempt of the review. |
| `repair_round` | INTEGER | no | Repair round of the review. |
| `source_tree` | TEXT | no | Source tree the review judged. |
| `ordinal` | INTEGER | no | Position of the lens in the revision's selection. |
| `finding` | INTEGER | no | Position of the finding in the review, from 1. |
| `severity` | TEXT | no | critical or minor. |
| `description` | TEXT | no | Nonblank finding: location, trigger, consequence and correction. |

- PK `(attempt_id, repair_round, source_tree, ordinal, finding)`.
- FK `(attempt_id, repair_round, source_tree, ordinal)` → `lens_reviews(attempt_id, repair_round, source_tree, ordinal)`.

### lens_reviews

One finished specialist review of one source state in one repair round: the lens, the step that ran it and whether it found a critical problem. A resumed attempt reads these rows instead of reviewing the same tree again; a later repair round has no rows and is reviewed by every lens again, whether or not the repair changed the tree. Rows are never updated.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Attempt that ran the review. |
| `repair_round` | INTEGER | no | Repair rounds already spent when the review ran, 0 to 10. |
| `source_tree` | TEXT | no | 40- or 64-character source tree the review judged. |
| `ordinal` | INTEGER | no | Position of the lens in the revision's selection, from 1. |
| `lens` | TEXT | no | Lens name as the revision pinned it. |
| `step_id` | INTEGER | no | The review step; its provider session is closed after the turn. |
| `critical` | INTEGER | no | 1 when any finding is critical, including an unmet criterion or a failed verdict. |
| `summary` | TEXT | no | The reviewer's nonblank summary. |

- PK `(attempt_id, repair_round, source_tree, ordinal)`.
- FK `(attempt_id)` → `attempts(id)`.
- FK `(step_id)` → `attempt_steps(id)`.
- UQ `(step_id)`.

### model_calls

Billable provider requests, including project planning before a task exists. Input is always UNCACHED input; cache-read and cache-write are disjoint buckets. Running calls have no finish time or error. Failed and interrupted calls require an error. They also require a finish time except when orphan settlement interrupts a call linked to an attempt step after the supervisor dies. In that case the end time is unknown and the finish time is NULL.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | yes | Task context, or NULL for project planning. |
| `revision` | INTEGER | yes | Exact task revision; NULL together with task_id. |
| `step_id` | INTEGER | yes | Attempt phase, if this call belongs to execution. |
| `session_id` | INTEGER | yes | Actual session when applicable; NULL for calls without a session. |
| `role` | TEXT | no | planning, execution, review, validation, remediation, ops. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `model` | TEXT | no | Explicit model identifier. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting, not an invented sentinel. |
| `request_key` | TEXT | no | Unique idempotency/correlation key. |
| `state` | TEXT | no | running, succeeded, failed, interrupted. |
| `started_at_ms` | INTEGER | no | Start time. |
| `finished_at_ms` | INTEGER | yes | Finish time. NULL while running or when orphan settlement interrupts the call after the supervisor dies and the end time is unknown. |
| `input_tokens` | INTEGER | yes | Uncached input tokens for every provider; NULL means unreported. |
| `cache_read_tokens` | INTEGER | yes | Tokens read from cache, disjoint from uncached input and cache writes. |
| `cache_write_tokens` | INTEGER | yes | Tokens written to cache, disjoint from uncached input and cache reads. |
| `output_tokens` | INTEGER | yes | Provider-reported output count; nullable, nonnegative. |
| `cost_microusd` | INTEGER | yes | Authoritative normalized cost, nonnegative; NULL means unreported. |
| `error` | TEXT | yes | Nonblank failure/interruption explanation; otherwise NULL. |

- PK `(id)`.
- FK `(session_id, project_id, provider)` → `ai_sessions(id, project_id, provider)`.
- FK `(step_id, project_id, task_id, revision)` → `attempt_steps(id, project_id, task_id, revision)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ix_calls_session`: `INDEX ix_calls_session ON model_calls(session_id)`.
- Index `ix_calls_step`: `INDEX ix_calls_step ON model_calls(step_id)`.
- Index `ix_calls_task`: `INDEX ix_calls_task ON model_calls(task_id, revision, id)`.
- Index `ix_calls_project`: `INDEX ix_calls_project ON model_calls(project_id, id)`.
- UQ `(request_key)`.

### factory_improvements

A task a factory report filed to improve one metric of its project. `metric` is one of the
per-task figures of `ktask stats` (`cost`, `work`, `checks`, `review`, `waits`, `idle`,
`interventions`, `owner_wait`, `escaped`, `remediation`, `repair_rounds`); lower is better for
every one. `baseline` is ktask's own measurement over the `baseline_tasks` delivered tasks of the
project when the report filed the task, never a number the planner wrote. A later report
measures the tasks delivered after this one was and records the result in
`factory_report_effects`. Reads use `ix_factory_improvements_project`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | The improvement task. |
| `report_id` | INTEGER | no | The report that filed it. |
| `project_id` | INTEGER | no | The project that owns the problem and the task. |
| `metric` | TEXT | no | The metric the task is to move. |
| `baseline` | REAL | no | The metric's value when filed; positive, since a zero cannot improve. |
| `baseline_tasks` | INTEGER | no | Delivered tasks the baseline averages. |
| `expected` | TEXT | no | The result the report expects, in words. |
| `target` | REAL | no | The value of the metric that meets it. |

- PK `(task_id)`.
- FK `(report_id)` → `factory_reports(id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- Index `ix_factory_improvements_project` on `(project_id, metric)`.

### factory_report_effects

What a report measured of an earlier improvement: the metric over the tasks delivered after it,
against its baseline. `pending` says why nothing can be measured yet (the task is open, or fewer
than three tasks were delivered since) and is tried again by the next report; `moved`,
`not_moved` (within 5% of the baseline) and `worse` end the checking, and the last two carry a
proposal to revert; `withdrawn` is a task that was cancelled or replaced.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `report_id` | INTEGER | no | The report that stated the effect. |
| `task_id` | INTEGER | no | The improvement checked. |
| `verdict` | TEXT | no | pending, moved, not_moved, worse or withdrawn. |
| `measured` | REAL | yes | The metric over the tasks delivered since; NULL when none was measured. |
| `measured_tasks` | INTEGER | no | Tasks delivered since the improvement. |
| `note` | TEXT | no | The statement the report prints. |
| `proposal` | TEXT | yes | The proposal to revert; set exactly for `not_moved` and `worse`. |

- PK `(report_id, task_id)`.
- FK `(report_id)` → `factory_reports(id)`.
- FK `(task_id)` → `factory_improvements(task_id)`.

### factory_report_traps

The costliest traps or bottlenecks of a report, ranked, at most three. `source` names the
recorded figure the trap stands on (`sink:<name>` or `cause:<cause>/<source>` of `ktask
stats`); `lost_ms` and `cost_microusd` are that figure's measured time and cost, never what the
planner wrote.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `report_id` | INTEGER | no | The report. |
| `rank` | INTEGER | no | 1 to 3, costliest first. |
| `source` | TEXT | no | The recorded figure the trap stands on. |
| `title` | TEXT | no | The trap in one line. |
| `lost_ms` | INTEGER | no | Measured time of the figure. |
| `cost_microusd` | INTEGER | yes | Measured cost of the figure; NULL when none was reported. |
| `evidence` | TEXT | no | What shows it, in the planner's words. |

- PK `(report_id, rank)`.
- FK `(report_id)` → `factory_reports(id)`.

### factory_reports

One factory report, written by the planner after every `report_every_tasks` delivered tasks of
all projects, or the note that one failed. A report states what changed since the previous
ready one, ranks the traps and files at most three improvement tasks; a failed report records
its error, never stops task execution, and the next one falls due one threshold after its
`delivered`. `omitted` lists, one line each, what the report proposed and did not file, and why.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Report number. |
| `state` | TEXT | no | ready or failed. |
| `delivered` | INTEGER | no | Delivered tasks of every project when the report fell due. |
| `created_at_ms` | INTEGER | no | When it was recorded. |
| `planner` | TEXT | yes | Provider and model that wrote it; set for a ready report. |
| `summary` | TEXT | yes | The one-screen summary; set for a ready report. |
| `changes` | TEXT | yes | What changed since the previous report; set for a ready report. |
| `omitted` | TEXT | yes | Proposed improvements not filed, with the reason. |
| `error` | TEXT | yes | Why a failed report failed. |

- PK `(id)`.

### factory_settings

The one row of the factory report settings; absent until the owner changes the default.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Always 1. |
| `report_every_tasks` | INTEGER | no | Delivered tasks, across all projects, between two reports; positive, 25 by default. |

- PK `(id)`.

### failure_causes

The one cause the ops role tagged on a failed check, a blocker, a remediation turn, a failed
attempt or an owner escalation, with its one-sentence reason, so the time and cost lost can be
summed per cause. The cause list is defined once, in `application::cause`, and is fixed:

- `task_defect`: The task's own change is wrong, incomplete or untested.
- `unrelated_test`: A test or check the task did not touch fails every time.
- `flaky_test`: A test fails intermittently, by timing or ordering.
- `environment`: The machine, network, disk or tooling failed outside the work.
- `login_or_limit`: A login, quota, rate limit or time limit stopped the work.
- `protocol`: An agent broke the reply, report or callback format.
- `scope`: The task or a review asked for more or less than the goal.
- `prerequisite`: A required tool, capability or setup was missing.
- `unknown`: Ops could not tell; also the cause ktask writes when no ops model answered, so no record is asked about twice and tagging never stops work.

`source` says what is tagged: `check` is a failed check step, `blocker` a review or validation
step that requested changes, `remediation` a remediator turn, `attempt` a failed attempt and
`escalation` a question to the owner. Time and cost lost are never copied here: they are read
from the tagged record, a step's own duration and model calls, an attempt's active time and the
calls of its steps, and an escalation's wait for the owner. A failed attempt contains its own
steps, so `ktask stats` sums each source separately and never adds one to another. `ktask show`
reports the causes of a task and `ktask stats` those of the project, per cause and source.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Row identity. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Task concerned. |
| `source` | TEXT | no | check, blocker, remediation, attempt or escalation. |
| `attempt_id` | INTEGER | yes | The attempt concerned; set for every source but an escalation. |
| `step_id` | INTEGER | yes | The tagged step; set for a check, blocker or remediation. |
| `message_id` | INTEGER | yes | The discussion message of the tagged escalation; set only for an escalation. |
| `cause` | TEXT | no | One cause of the list above. |
| `reason` | TEXT | no | Ops' one nonblank sentence for the cause. |
| `author` | TEXT | no | Provider and model that tagged it, or ktask for `unknown` written without an answer. |
| `recorded_at_ms` | INTEGER | no | When the cause was recorded. |

- PK `(id)`.
- FK `(step_id)` → `attempt_steps(id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.
- FK `(task_id, message_id)` → `discussion_messages(task_id, id)` ON DELETE CASCADE.
- Index `ux_failure_causes_step` unique on `(step_id)` where set: a step has one cause.
- Index `ux_failure_causes_attempt` unique on `(attempt_id)` where `source = 'attempt'`.
- Index `ux_failure_causes_message` unique on `(message_id)` where set.
- Index `ix_failure_causes_project` on `(project_id, cause)`.

### ops_records

What the ops role said or did about a task: the one-sentence summary of a failure, fault or
item that needs the owner, a routine case it settled or passed on, and an owner request it
carried out or declined. Every row is an AI's; all but summaries also appear in `events` as
`ops.*`. A summary's `subject` is the SHA-256 of the raw text it stands in for, so it is shown
only beside exactly that text and each text is asked about once; a case's `subject` names the
case, recorded before it is applied so an interrupted settlement is not applied twice. Reads use
`ix_ops_records_task`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Row identity. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Task concerned. |
| `attempt_id` | INTEGER | yes | The attempt concerned; NULL before a task's first one. |
| `kind` | TEXT | no | summary, settled, passed_on, action or declined. |
| `subject` | TEXT | no | Digest of the summarized text, or the name of the case or request. |
| `sentence` | TEXT | yes | One plain sentence; NULL only for a summary ops could not give, leaving the raw text. |
| `evidence` | TEXT | yes | What a settlement or action rested on; required for both. |
| `author` | TEXT | no | Provider and model that answered. |
| `recorded_at_ms` | INTEGER | no | When the answer was recorded. |

- PK `(id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.

### output_pruning

One marker per attempt whose output content was deliberately removed. Task, attempt, step and judgment records remain intact.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Owning attempt. |
| `pruned_at_ms` | INTEGER | no | Cleanup time. |
| `size_bytes` | INTEGER | no | Original output content bytes. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### output_pruning_progress

Tracks bytes removed in bounded output batches until the last row is removed and the
completed `output_pruning` marker is written in the same transaction. A zero-byte row
also carries an eligible attempt across batches after its last artifact is pruned.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Attempt with pending or partially removed output. |
| `size_bytes` | INTEGER | no | Output bytes removed so far. |
| `removed_records` | INTEGER | no | Output records removed so far; zero distinguishes a pending intent from partial deletion. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### owner_interventions

One row per action a human owner took on a task, written with the action: approve, reject,
edit, move, run, resume, retry, restart, pause, stop, mark done, stop after, cancel, supersede,
copy, breakdown, reply and require (`promote`, `answer`, `recheck` and `decline_dependency`
remain on rows recorded while those actions existed). An AI
actor's action is never recorded, and neither is an automatic continuation. One action is one
row, including a Restart (stop, then start) and a Stop completed later by a running worker.
Indexed by `ix_owner_interventions_task`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Row identity. |
| `task_id` | INTEGER | no | Task acted on. |
| `attempt_id` | INTEGER | yes | The task's latest attempt when the owner acted; NULL before its first one. |
| `action` | TEXT | no | What the owner did. |
| `actor` | TEXT | no | Nonblank name of the human actor. |
| `occurred_at_ms` | INTEGER | no | When the action was recorded. |

- PK `(id)`.
- FK `(task_id)` → `tasks(id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.

### owner_waits

Intervals in which work waited on the owner, apart from an attempt's active and provider-wait
time. An interval opens when an attempt pauses or fails (the `owner_wait_attempt_*` triggers
record this; they change no task state), when a task asks the owner a question, or when the
queue reaches a draft, Human work or a storage reserve. It ends with the action that resolves
it, which for a question is the planner's revision from the reply; an edit, a move or a reply
by itself leaves it open. An interval the supervisor resolves by
itself (automatic recovery, a provider wait, inserted prerequisites) is deleted. A task has at
most one open interval (`ux_owner_waits_open`); reads by task and attempt use
`ix_owner_waits_task`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Row identity. |
| `task_id` | INTEGER | no | Waiting task. |
| `attempt_id` | INTEGER | yes | The task's latest attempt when the wait began; NULL before its first one. |
| `started_at_ms` | INTEGER | no | When work first needed the owner. |
| `ended_at_ms` | INTEGER | yes | When the owner resolved it; NULL while it is still waiting. |

- PK `(id)`.
- FK `(task_id)` → `tasks(id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.

### pending_controls

One project-scoped Stop or Mark done request and its completion receipt. The request is
recorded before pausing a running worker, then completed once under the workspace lease.
A completed row remains available to the issuing CLI or TUI until the next request replaces it.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project with the controlled runner. |
| `task_id` | INTEGER | no | Target task. |
| `attempt_id` | INTEGER | no | Running attempt targeted when the request was recorded. |
| `action` | TEXT | no | stop or done. |
| `reason` | TEXT | no | Owner-supplied reason; may be empty for the default reason. |
| `actor_kind` | TEXT | no | human or ai attribution from the issuer. |
| `actor` | TEXT | no | Nonblank issuing actor name. |
| `state` | TEXT | no | requested or completed. |
| `stash` | TEXT | yes | Named Git stash holding the target attempt's uncommitted work, if any. |
| `stash_checked` | INTEGER | no | 1 once the stash decision is recorded; prevents a retry from touching later work. Default 0. |
| `completed_version` | INTEGER | yes | Target task version after completing the request. |

- PK `(project_id)`.
- FK `(attempt_id)` → `attempts(id)`.
- FK `(task_id)` → `tasks(id)`.
- FK `(project_id)` → `projects(id)`.

### project_checks

Configured tool commands (tests, Clippy, etc.), distinct from AI review and goal validation. A step snapshots the command actually executed.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | no | Owning project. |
| `name` | TEXT | no | Nonblank name. |
| `command` | TEXT | no | Shell command executed by the supervisor. |
| `working_directory` | TEXT | no | Working directory relative to the project root; validated by runner. |
| `timeout_ms` | INTEGER | no | Positive execution timeout. |
| `enabled` | INTEGER | no | 0 disabled; 1 enabled. |
| `quick` | INTEGER | no | Selects the ten-minute quick-check preset when applying defaults. |
| `report_required` | INTEGER | no | Whether this check requires a complete version 1 project report. |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- UQ `(id, project_id)`.
- UQ `(project_id, name)`.

### resource_high_water

The most any successful attempt of a project needed of each limit. Configuration and task start warn when a limit has less than twice that headroom.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project. |
| `limit_name` | TEXT | no | Measured limit. |
| `value` | INTEGER | no | Largest need. |
| `attempt_id` | INTEGER | no | Attempt that set it. |

- PK `(project_id, limit_name)`.
- FK `(project_id)` → `projects(id)`.
- FK `(attempt_id)` → `attempts(id)`.

### resource_limit_settings

Resource limits the owner stored. A NULL project is the instance default. `extended` is a raise ktask made for steady evidence growth; it stays under the ceiling and an owner's value removes it.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | yes | Project; NULL for the instance default. |
| `limit_name` | TEXT | no | Limit, including runner_log_bytes. |
| `value` | INTEGER | yes | Stored limit; NULL inherits. |
| `extended` | INTEGER | yes | Automatic raise of a project. |
| `ceiling` | INTEGER | yes | Stored owner ceiling. |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ux_resource_limit_settings`: `UNIQUE INDEX ux_resource_limit_settings ON resource_limit_settings(ifnull(project_id, 0), limit_name)`.

### resource_pauses

Why a paused attempt waits on a limit or the storage budget; resuming the attempt removes it. A deterministic pause is not resumed until its limit or, where recorded, its source changes, or, for storage, room is reclaimed.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `attempt_id` | INTEGER | no | Paused attempt. |
| `limit_name` | TEXT | no | Resource limit, storage_max_bytes or storage_max_files. |
| `value` | INTEGER | no | Limit in force at the pause. |
| `measured` | INTEGER | yes | Measured need, when known. |
| `deterministic` | INTEGER | no | 1 when repeating the work would pause again. |
| `source_tree` | TEXT | yes | Source tree, when changed source could change the outcome. |
| `claim` | INTEGER | no | What a refused storage write would have added to the allocation; zero otherwise. |

- PK `(attempt_id)`.
- FK `(attempt_id)` → `attempts(id)`.

### task_briefs

Ops' brief of a task's discussion, one version for each batch of new messages. A failed call is a
version too: it keeps the previous text and says why in `note`. Agents read the latest version;
`attempt_steps.brief_version` records which one each AI turn read, and a verdict is stale when a
newer `material` version exists.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Briefed task. |
| `version` | INTEGER | no | Version, from 1. |
| `through_message` | INTEGER | no | Newest message this version accounts for. |
| `text_message` | INTEGER | no | Newest message the text covers; 0 without text. |
| `text` | TEXT | yes | The brief, citing message numbers. |
| `note` | TEXT | yes | Why this version has no new text. |
| `material` | INTEGER | no | Whether the owner spoke or the text changed. |
| `author` | TEXT | no | Ops model asked, an AI. |
| `created_at_ms` | INTEGER | no | Time written. |

- PK `(task_id, version)`.
- Unique `(task_id, through_message)`.
- FK `(task_id)` → `tasks(id)` ON DELETE CASCADE.

### tool_generations

Retained, no longer used. It held instance-scoped records of tool installations.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable generation ID. |
| `name` | TEXT | no | Normalized tool name. |
| `version` | TEXT | no | Concrete registered version. |
| `platform` | TEXT | no | Target operating system. |
| `architecture` | TEXT | no | Target architecture. |
| `components_json` | TEXT | no | Normalized component set as JSON. |
| `path` | BLOB | no | Canonical installation path bytes. |
| `provenance` | TEXT | no | external or managed. |
| `observed_signature` | TEXT | no | Targeted installation metadata signature at registration or refresh. |
| `row_version` | INTEGER | no | Positive optimistic refresh guard. |
| `created_at_ms` | INTEGER | no | Registration time. |

- PK `(id)`.
- UQ `(path)`.

### project_tools

Retained, no longer used. It held one selected generation per tool name and project.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project using the generation. |
| `name` | TEXT | no | Normalized tool name. |
| `generation_id` | INTEGER | no | Selected registered generation. |
| `row_version` | INTEGER | no | Positive optimistic binding guard. |

- PK `(project_id, name)`.
- FK `(project_id)` → `projects(id)`.
- FK `(generation_id)` → `tool_generations(id)`.

### project_tool_epochs

Retained, no longer used. It held a monotonic revision of the project's tool bindings.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose tool environment changed. |
| `epoch` | INTEGER | no | Positive binding revision. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### provision_policy

Retained, no longer used. It held a per-project switch for automatic provisioning.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project whose policy is recorded. |
| `enabled` | INTEGER | no | 1 enables reviewed recipes; 0 selects manual setup. |
| `row_version` | INTEGER | no | Positive optimistic policy guard. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### provision_consents

Retained, no longer used. It held license consents for provisioning recipes.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Project accepting the license. |
| `recipe` | TEXT | no | Reviewed recipe name. |
| `source_id` | INTEGER | no | Registered source SDK generation. |
| `license_sha256` | TEXT | no | Digest of the accepted license files. |
| `bootstrap_sha256` | TEXT | no | Digest of the accepted command-line tool. |
| `actor_kind` | TEXT | no | Human actor only. |
| `actor_name` | TEXT | no | Human actor attribution. |
| `accepted_at_ms` | INTEGER | no | Acceptance timestamp. |

- PK `(project_id, recipe, source_id)`.
- FK `(source_id)` → `tool_generations(id)`.
- FK `(project_id)` → `projects(id)`.

### project_delivery

Versioned project Git policy. Configuration changes are blocked during live attempts or
execution sessions. Only recorded owned PR tips may be replaced using an exact lease.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `row_version` | INTEGER | no | Optimistic configuration guard. |
| `mode` | TEXT | no | Registration uses the shared delivery mode, initially direct. |
| `remote` | TEXT | no | Remote selected from repository metadata at registration. Empty when unresolved. |
| `base_branch` | TEXT | no | Delivery branch discovered from repository metadata. Empty when unresolved. |
| `branch` | TEXT | yes | Project-owned PR branch. |
| `owned_tip` | TEXT | yes | Last acknowledged owned PR OID, SHA-1 or SHA-256. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### model_profiles

Named role/model/effort mappings shared by the instance's projects. A profile only maps roles to models for the existing provider adapters. `row_version` guards concurrent edits and increments when the name or roles change; deletion is refused while any `projects.profile_id` or `user_defaults.default_profile_id` selects the profile.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `name` | TEXT | no | Unique case-insensitively, 1 to 64 characters; "none" is reserved by the CLI and forms. |
| `row_version` | INTEGER | no | Positive optimistic guard, default 1. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `updated_at_ms` | INTEGER | no | Last change time. |

- PK `(id)`.
- UQ `(name)` (NOCASE).

### model_profile_roles

The roles one profile sets. A role without a row inherits the user defaults.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `profile_id` | INTEGER | no | Owning profile; deleting a profile deletes its roles first. |
| `role` | TEXT | no | planning, execution, review, validation, remediation, and ops. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `model` | TEXT | no | Explicit model identifier, chosen by the owner. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting. |

- PK `(profile_id, role)`.
- FK `(profile_id)` → `model_profiles(id)`.

### project_lens_defaults

The ordered lenses a project's new tasks select unless a task chooses its own. No rows means the ordinary single review. Names are resolved when a revision is defined, so a name with no definition left is refused then, not stored here.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `ordinal` | INTEGER | no | Review order, from 1. |
| `lens` | TEXT | no | Lens name, case-insensitive, at most once per project. |

- PK `(project_id, ordinal)`.
- FK `(project_id)` → `projects(id)`.
- UQ `(project_id, lens)`.

### project_models

A project's own model overrides, the layer above its selected profile. A role without a row inherits the profile, then `default_models`. Resolved values are copied into each new revision; later changes do not change existing tasks.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `role` | TEXT | no | planning, execution, review, validation, remediation, and ops. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `model` | TEXT | no | Explicit model identifier. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting, not an invented sentinel. |

- PK `(project_id, role)`.
- FK `(project_id)` → `projects(id)`.

### projects

Registered checkout. Names and canonical native root paths are independently unique.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `name` | TEXT | no | Nonblank name. |
| `root_path` | BLOB | no | Canonical native absolute path bytes (not necessarily UTF-8). |
| `created_at_ms` | INTEGER | no | Creation time. |
| `check_before_task` | INTEGER | no | 1 (default) runs the project checks on a task's clean starting commit before its first agent turn; a red start enters bounded automatic repair with the original task goal. 0 skips that run. |
| `agent_network` | INTEGER | no | 1 (default) enables network for writable agent turns. |
| `cache_maintenance_command` | TEXT | yes | Owner-selected shell command for this checkout. NULL (default) disables maintenance. Moving the registration to another folder clears the command. |
| `cache_maintenance_timeout_ms` | INTEGER | no | Positive per-project maintenance timeout in milliseconds. Defaults to 10000. The runner caps it at the task's remaining active time. Disabling maintenance or moving the project preserves the saved timeout. |
| `cache_maintenance_version` | INTEGER | no | Nonnegative version for guarding concurrent edits. Defaults to 0 and advances on edits and folder moves. |
| `initial_continuation` | TEXT | no | Earlier run preference. Retained for V1 reconciliation and ignored. |
| `initial_planner_approval` | TEXT | no | Planner approval (automatic or review_required) the project started with; applies until it saves its own preferences. |
| `profile_id` | INTEGER | yes | Selected model profile; NULL inherits the user defaults alone. New projects start with `user_defaults.default_profile_id`. A selected profile cannot be deleted. |
| `transcript_recovery_cursor` | INTEGER | no | Last step considered in the historical transcript recovery sweep. |

- PK `(id)`.
- UQ `(root_path)`.
- UQ `(name)`.
- FK `(profile_id)` → `model_profiles(id)`.

### project_retention

Project-specific minimum age for terminal attempts on closed tasks. A missing row means 30 days; version guards concurrent policy edits.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `days` | INTEGER | no | Minimum completed attempt age in days; 0 allows immediate cleanup. A hard floor: capacity pressure, automatic housekeeping and manual cleanup never delete younger evidence. |
| `version` | INTEGER | no | Positive policy version. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### project_storage_limits

Per-project byte and file limits for the shared instance allocation. The smallest configured values across registered projects govern their shared instance; a missing row uses the service defaults of 8 GiB and 100,000 entries. The default is several GiB because a self-hosting instance's SQLite file alone can exceed 1 GiB. The retention policy version guards edits to both limits.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `max_bytes` | INTEGER | no | Maximum allocated bytes, from 1 MiB through 1 TiB. |
| `max_files` | INTEGER | no | Maximum allocated files and directories, from 16 through 10,000,000. |

- PK `(project_id)`.
- FK `(project_id)` → `projects(id)`.

### pull_request_observations

The latest successful remote observation of a recorded PR. A later response cannot undo
a merge or replace an observation from a newer request with an older non-merged state.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `url` | TEXT | no | Recorded PR URL stored in lowercase so matching receipts share one observation. |
| `state` | TEXT | no | OPEN, MERGED, or CLOSED. CLOSED means closed without merging. |
| `observed_at_ms` | INTEGER | no | Observation request time in epoch milliseconds. |

- PK `(project_id, url)`.
- FK `(project_id)` → `projects(id)`.

### recovery_repairs

The supervisor and observer share this history of authorized repairs. The key binds the
proposed plan to the original diagnostic and workspace tree.
An attempt records authorization and its repair round in the same transaction that
installs the plan. New observer approvals use `observer.repair_approved` in the event log.
When a worker repairs Git preparation, `recovery.preparation_tree` records a digest of its
resulting tree, baseline commit, branch and delivery destination in the transaction that
completes the worker step. The supervisor checks this receipt before accepting those edits.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Task that owns the repair. |
| `revision` | INTEGER | no | Exact definition under which the repair was authorized. |
| `repair_key` | TEXT | no | SHA-256 of the normalized plan and its evidence. |
| `attempt_id` | INTEGER | no | Attempt that adopted the repair. |

- PK `(task_id, revision, repair_key)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.

### direction_calls

The final judge's call at the end of each round: is the work getting closer to done, and is
this the right direction? One row per validation verdict, written in the transaction that
finishes its step. A redirect keeps the plan the worker follows in the next round; a question
keeps what the owner is asked. Reads go by task, so the calls carry across attempts, restarts
and replans of the same task. A redirect never marks the task remediated.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `step_id` | INTEGER | no | Validation step that made the call. |
| `attempt_id` | INTEGER | no | Attempt of that step. |
| `task_id` | INTEGER | no | Task that owns the attempt. |
| `repair_round` | INTEGER | no | Repair rounds already spent when the verdict was given, from 0 through 10. |
| `call` | TEXT | no | `improving`, `redirect` (not improving, or the wrong approach) or `question` (the better direction changes a requirement). |
| `evidence` | TEXT | no | What the judge compared with the earlier rounds. |
| `plan` | TEXT | yes | Redirect plan: what to drop, the different approach, the component that owns the behaviour and how to prove it. Set exactly for `redirect`. |
| `question` | TEXT | yes | The one question for the owner, with the smaller alternative and its cost. Set exactly for `question`. |
| `recorded_at_ms` | INTEGER | no | Unix time in milliseconds when the verdict was recorded. |

- PK `(step_id)`.
- FK `(step_id)` → `attempt_steps(id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.

### repair_round_output

Links each new repair round to its bounded start marker in the ordered attempt log. The marker
is written with the round and ages out with the log. It occupies storage while retained and is
excluded from the producer's output budget.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `event_id` | INTEGER | no | Starting workflow event of the repair round. |
| `attempt_id` | INTEGER | no | Attempt whose log contains the marker. |
| `sequence` | INTEGER | no | Position of the marker in the attempt log. |

- PK `(event_id)`.
- FK `(event_id)` → `repair_rounds(event_id)` ON DELETE CASCADE.
- FK `(attempt_id, sequence)` → `attempt_output(attempt_id, sequence)` ON DELETE CASCADE.
- UNIQUE `(attempt_id, sequence)`.

### repair_rounds

Owner-facing explanations for repairs after a Baseline timeout, Verify, or Validate. The workflow event
and the round are recorded together. The event identifies the round across pause and resume, even if
a later remediation plan reuses the displayed round number. V1 reconciliation rebuilds missing
Baseline timeout rounds and recovers older Verify diagnoses from their recorded workflow and steps.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `event_id` | INTEGER | no | Workflow progress event that started this repair. |
| `round` | INTEGER | no | Displayed repair round, from 1 through 10. |
| `stage` | TEXT | no | Originating workflow stage, baseline, verify, or validate. |
| `check_name` | TEXT | yes | Name of the check for Baseline and Verify. NULL for Validate. |
| `summary` | TEXT | yes | Model-written explanation of the failure and repair. NULL when pending or unavailable. |
| `timeout_reason` | TEXT | yes | Original diagnosis for a Baseline or Verify timeout. NULL for other repairs. |
| `worker_claim` | TEXT | yes | The worker's unverified change statement from its completed repair step. |
| `closed` | INTEGER | no | 0 while Current can show the repair explanation. 1 when only history retains it. |

- PK `(event_id)`.
- FK `(event_id)` → `events(id)` ON DELETE CASCADE.

### resource_breaches

A storage limit that stopped its producer in an attempt, and the remediation model's decision on it. An undecided row is diagnosed before more work; an `extend` row raises that one limit for its attempt, at most twice per limit. Stats count decisions per limit.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `attempt_id` | INTEGER | no | Attempt whose producer was stopped. |
| `limit_name` | TEXT | no | scratch_bytes, scratch_entries, artifact_file_bytes, artifact_attempt_bytes, artifact_attempt_files, output_bytes or output_rows. |
| `configured` | INTEGER | no | Limit in effect when it was breached. |
| `measured` | INTEGER | no | Use measured against that limit. |
| `cause` | TEXT | no | Stable key of what filled the budget; digit runs are ignored. |
| `summary` | TEXT | no | Bounded summary the remediation model read; may be empty. |
| `report` | TEXT | no | The owner's text for the breach, the pause reason on escalation. |
| `output_end` | INTEGER | no | Last output sequence of the attempt when the breach was recorded; the transcript the judge reads ends here. |
| `detected_at_ms` | INTEGER | no | Time of the breach. |
| `decision` | TEXT | yes | repair, extend or escalate. NULL until diagnosed. |
| `reason` | TEXT | yes | Reason recorded with the decision. |
| `extended_to` | INTEGER | yes | New effective limit of an extend decision. |
| `repair_plan` | TEXT | yes | Concrete plan selected by the remediation model. |
| `repair_tree` | TEXT | yes | Source tree on which this plan was selected. |
| `repair_environment` | TEXT | yes | Retained, no longer used: NULL on new rows. |
| `decided_at_ms` | INTEGER | yes | Time of the decision. |

- PK `(id)`.
- FK `(attempt_id)` → `attempts(id)`.
- Index `resource_breaches_attempt`: `INDEX resource_breaches_attempt ON resource_breaches(attempt_id, limit_name)`.

### review_lenses

User-scope (`project_id` NULL) and project-scope review lenses: named specialist review instructions. A project row overrides the user row, and both override the built-in lenses, by name. See `ktask lens list` for the effective list. Instructions use `{{title}}`, `{{goal}}`, `{{criteria}}`, `{{category}}` and `{{context}}` like category templates and are checked when saved. `row_version` guards concurrent edits. The supervisor's rules, evidence handling and response schema are not stored here.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | yes | Owning project for an override; NULL for the user scope. |
| `name` | TEXT | no | Lens name, 1 to 64 characters, unique per scope case-insensitively. |
| `description` | TEXT | no | One line saying what the lens looks for; may be empty. |
| `instructions` | TEXT | no | Nonblank review instructions with their placeholders. |
| `row_version` | INTEGER | no | Positive optimistic guard, default 1. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `updated_at_ms` | INTEGER | no | Last change time. |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ux_review_lenses_user`: `UNIQUE INDEX ux_review_lenses_user ON review_lenses(name) WHERE project_id IS NULL`.
- Index `ux_review_lenses_project`: `UNIQUE INDEX ux_review_lenses_project ON review_lenses(project_id, name) WHERE project_id IS NOT NULL`.

### revision_lenses

The ordered review lenses one exact revision pinned, with the instructions each had when the revision was defined. Written with the revision and never changed, so later edits of `review_lenses` or the project defaults cannot alter a running or resumed attempt. No rows means the ordinary single review (also Human revisions and revisions defined before lenses existed).

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `ordinal` | INTEGER | no | Review order, from 1. |
| `name` | TEXT | no | Lens name as resolved, at most once per revision. |
| `scope` | TEXT | no | built_in, user or project: the layer the lens came from. |
| `instructions` | TEXT | no | Nonblank instructions the review prompt renders. |

- PK `(task_id, revision, ordinal)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.
- UQ `(task_id, revision, name)`.

### revision_models

The executor and effort for one exact revision. A revision may omit it. AI execution requires
the executor and current review, validation and remediation defaults.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `role` | TEXT | no | execution. |
| `provider` | TEXT | no | Provider/adapter identifier; never a credential. |
| `model` | TEXT | no | Explicit model identifier. |
| `effort` | TEXT | yes | Provider-supported effort; NULL means no effort setting, not an invented sentinel. |

- PK `(task_id, revision, role)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.

### revision_categories

The category snapshot one exact revision was defined with. Written with the revision and never changed, so later edits of `work_categories` cannot alter a running or resumed attempt. Absent for Human revisions and for revisions defined before categories existed, which run the built-in category of their kind.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `snapshot_id` | INTEGER | no | The pinned category, shared by every revision defined while it was unchanged. |

- PK `(task_id, revision)`.
- FK `(snapshot_id)` → `category_snapshots(id)`.
- FK `(task_id, revision)` → `task_revisions(task_id, revision)`.

### schema_migrations

Immutable migration ledger. Exact applied SQL detects changed migration files; version is positive and name unique.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `version` | INTEGER | no | Positive migration number, not AUTOINCREMENT. |
| `name` | TEXT | no | Nonblank name. |
| `sql` | TEXT | no | Exact applied migration SQL. |
| `applied_at_ms` | INTEGER | no | Application timestamp. |

- PK `(version)`.
- UQ `(name)`.

### task_lifecycle_events

Every closure is an append-only record; rows with action reopened were written by the
former Reopen command. Attempts, usage and evidence remain on their original rows.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable event row ID. |
| `task_id` | INTEGER | no | Task whose lifecycle changed. |
| `action` | TEXT | no | closed or reopened. |
| `outcome` | TEXT | yes | Closure result; NULL for reopen. |
| `actor_kind` | TEXT | no | human, ai or system. |
| `actor` | TEXT | no | Nonblank actor name. |
| `reason` | TEXT | no | Nonblank reason. |
| `occurred_at_ms` | INTEGER | no | Time of closure or reopen. |

- PK `(id)`.
- FK `(task_id)` → `tasks(id)`.
- Index `ix_task_lifecycle_events_task`: `INDEX ix_task_lifecycle_events_task ON task_lifecycle_events(task_id, id)`.

### task_links

Directed relationships between ordinary tasks in the same project. Self-links are forbidden; dependency cycles are rejected by commands.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Owning task. |
| `related_task_id` | INTEGER | no | Target of the directed relationship. |
| `kind` | TEXT | no | repairs, replaces, depends_on, derived_from. |

- PK `(task_id, related_task_id, kind)`.
- FK `(related_task_id, project_id)` → `tasks(id, project_id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- Index `ix_task_links_related`: `INDEX ix_task_links_related ON task_links(related_task_id, project_id)`.

### task_requirements

Bounded local prerequisites and their latest deterministic probe result. A task can have at most
16 distinct requirements; a live worker can request one only through its guardian capability.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable requirement ID. |
| `project_id` | INTEGER | no | Owning project. |
| `task_id` | INTEGER | no | Current task needing this prerequisite. |
| `attempt_id` | INTEGER | yes | Discovering live attempt, if any. |
| `kind` | TEXT | no | executable and capability have local probes. sdk_component and registered_tool are recorded but dismissed before entering a wait. |
| `item` | TEXT | no | Prerequisite identity, such as an executable name or local capability path. |
| `required_version` | TEXT | yes | Version token interpreted using the bound. |
| `version_bound` | TEXT | no | `minimum` (default), `exact`, or `maximum`. Both limits are inclusive. |
| `version_reason` | TEXT | yes | Short evidence for the bound. Required for new versioned declarations. Older rows can have no reason. |
| `version_dropped` | INTEGER | no | The remediator verified the tool and removed its version constraint while retaining the original request. |
| `scope` | TEXT | no | task, project, or host. |
| `stage` | TEXT | no | baseline, execution, check, review, or validation. |
| `reproduction` | TEXT | no | Bounded observed failure and reproduction. |
| `requested_by_kind` | TEXT | no | human, ai, or system. |
| `requested_by` | TEXT | no | Explicit requesting actor. |
| `state` | TEXT | no | unverified, waiting, or satisfied. Satisfied requests have passed their probe or been dismissed. |
| `observed` | TEXT | yes | Latest bounded local probe result. |
| `checked_at_ms` | INTEGER | yes | Latest probe time. |
| `necessity` | TEXT | yes | Decision about whether the requirement can block the task. Values are confirmed and dismissed. Null means the request has no independent decision. Explicit declarations and system bindings carry their own authority. |
| `necessity_reason` | TEXT | yes | Evidence-backed reason for the independent necessity decision. |
| `install_tree` | TEXT | yes | Git tree of files a task checkpoint would include before project-local installation or verification can write. Retained across interruption until those files match the saved tree or Stop preserves the attempt's work. |
| `created_at_ms` | INTEGER | no | Request time. |

- PK `(id)`.
- FK `(attempt_id, task_id)` → `attempts(id, task_id)`.
- FK `(task_id, project_id)` → `tasks(id, project_id)`.
- Index `ux_task_requirement_identity`: `UNIQUE INDEX ux_task_requirement_identity ON task_requirements(task_id, kind, item, coalesce(required_version,''), version_bound, scope, stage)`.
- Index `ix_task_requirements_pending`: `INDEX ix_task_requirements_pending ON task_requirements(task_id, state)`.

### task_revisions

Versioned definition, limits, and approval decision. Select the newest ready revision; expose a newer draft separately. Rejected/retired revisions never mask a usable revision. Commands forbid editing definitions already used by an attempt.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `task_id` | INTEGER | no | Owning task. |
| `revision` | INTEGER | no | Exact task revision number. |
| `lifecycle` | TEXT | no | draft, ready, rejected, retired. |
| `kind` | TEXT | no | ai, human or docs (AI-run work without project checks). |
| `title` | TEXT | no | Nonblank task title. |
| `goal` | TEXT | no | Nonblank task goal. |
| `change_reason` | TEXT | yes | Why this revision was created. |
| `created_by_kind` | TEXT | no | human, ai, or system; creator attribution, including drafts. |
| `created_by` | TEXT | no | Nonblank creator identifier. |
| `attempt_limit` | INTEGER | yes | Maximum charged attempts for the task across revisions; positive, NULL = unlimited. |
| `attempt_timeout_ms` | INTEGER | yes | Task limit: cumulative active time across all attempts in milliseconds; positive, NULL = unlimited. Waiting/paused time is excluded. |
| `stage_timeout_ms` | INTEGER | yes | Stage limit: longest one agent turn (execution, review, validation, remediator or repair) may run without a result, in milliseconds; restarts with every turn; positive, NULL = unlimited. A stalled turn fails as a timeout without spending budget and is repaired automatically. |
| `check_runs` | INTEGER | no | Positive full-suite run count for verification. The default of 1 permits ordinary reuse. Higher values require consecutive fresh passes in one series. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `decided_at_ms` | INTEGER | yes | Decision time, not before creation. |
| `decided_by_kind` | TEXT | yes | human, ai, system; NULL for draft. |
| `decided_by` | TEXT | yes | Decision actor identifier; NULL for draft. |

- PK `(task_id, revision)`.
- FK `(task_id)` → `tasks(id)`.
- Index `ix_revisions_ready`: `INDEX ix_revisions_ready ON task_revisions(task_id, lifecycle, revision DESC)`.

### tasks

Stable task identity, readiness, and final resolution. Execution status exists only on attempts; terminal lifecycle and closed timestamp must agree. Overrides/skips require actor and reason.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `stop_after_completion` | INTEGER | no | Marked unfinished task stops queue advancement on completion. Defaults to 0. |
| `project_id` | INTEGER | no | Owning project. |
| `order_key` | TEXT | no | Canonical fractional string, BINARY execution order; never NULL. |
| `lifecycle` | TEXT | no | new, ready, blocked, succeeded, succeeded_override, failed_skipped, superseded, cancelled, deleted. |
| `origin` | TEXT | no | human, planner, remediator, import, worker. |
| `origin_task_id` | INTEGER | yes | Source task for a follow-up draft (filed by a worker, or a finding the final judge deferred); required only when origin is worker. |
| `origin_attempt_id` | INTEGER | yes | Source attempt for a follow-up draft; required only when origin is worker. |
| `recovery_root_id` | INTEGER | yes | Original task whose automatic replan budget this prerequisite shares. |
| `automatic_replans` | INTEGER | no | Number of automatic remediator replans for the recovery root, at most ten. |
| `reset_pending` | INTEGER | no | Stop returned the task to Pending; the next Run starts fresh. Cleared when a new attempt starts. |
| `reset_worktree` | TEXT | yes | Unused; always NULL. Kept because V1 reconciliation cannot drop columns. |
| `planner_review` | INTEGER | no | Whether the planner still has to review the newest revision: 0 no, 1 due, 2 the review failed and is due again at the owner's next Run. Writing a revision sets 1. |
| `counted_from` | INTEGER | no | Attempts that existed when Run from Pending or Retry last restarted the limits; only later attempts count. Default 0. |
| `row_version` | INTEGER | no | Positive optimistic concurrency version, default 1. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `updated_at_ms` | INTEGER | no | Last command time; not before creation. |
| `closed_at_ms` | INTEGER | yes | Terminal resolution time; NULL for Queue. |
| `resolution_reason` | TEXT | yes | Operator/agent reason; mandatory for override and skip. |
| `resolved_by_kind` | TEXT | yes | human, ai, system; paired with resolved_by. |
| `resolved_by` | TEXT | yes | Actor identifier; mandatory with actor kind. |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- FK `(origin_attempt_id, origin_task_id)` → `attempts(id, task_id)`.
- FK `(origin_task_id)` → `tasks(id)`.
- FK `(recovery_root_id)` → `tasks(id)`.
- Index `ix_tasks_history`: `INDEX ix_tasks_history ON tasks(project_id, closed_at_ms DESC, id DESC)`.
- Index `ix_tasks_origin`: `INDEX ix_tasks_origin ON tasks(origin_task_id, order_key) WHERE origin_task_id IS NOT NULL`.
- UQ `(project_id, order_key)`.
- UQ `(id, project_id)`.

### user_defaults

The one row of reusable settings a newly registered project starts with; row_version guards concurrent edits. Never a command, path, remote or branch. Models live in `default_models`.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Always 1. |
| `row_version` | INTEGER | no | Increments on every save. |
| `agent_network` | INTEGER | no | Starting `projects.agent_network`. |
| `check_before_task` | INTEGER | no | Starting `projects.check_before_task`. |
| `check_timeout_ms` | INTEGER | no | Default full-check timeout in milliseconds. The factory value is 3600000. |
| `continuation` | TEXT | no | Earlier run preference. Retained for V1 reconciliation and ignored. |
| `planner_approval` | TEXT | no | Starting planner approval: automatic or review_required. |
| `delivery_mode` | TEXT | no | Starting delivery mode: local, direct or pr. |
| `models_configured` | INTEGER | no | A saved model set explicitly defines or clears each role. Fresh instances use the built-in Claude roles. |
| `default_profile_id` | INTEGER | yes | Profile a newly registered project selects; NULL means none. That profile cannot be deleted while set. |

- PK `(id)`.
- FK `(default_profile_id)` → `model_profiles(id)`.

### work_categories

User-scope (`project_id` NULL) and project-scope work categories: how to execute, review, validate and remediate a kind of work. A project row overrides the user row, and both override the built-in code, documents and art categories, by name. Templates use `{{title}}`, `{{goal}}`, `{{criteria}}`, `{{category}}` and `{{context}}`; they are checked when saved. `row_version` guards concurrent edits. The supervisor's rules, evidence handling and response schema are not stored here.

| Column | Type | Nullable | Definition |
| --- | --- | --- | --- |
| `id` | INTEGER | no | Stable row ID. |
| `project_id` | INTEGER | yes | Owning project for an override; NULL for the user scope. |
| `name` | TEXT | no | Category name, 1 to 64 characters, unique per scope case-insensitively. |
| `description` | TEXT | no | One line saying what the category is for; may be empty. |
| `run_checks` | INTEGER | no | 1 when the project's checks gate this work; 0 when they do not apply. |
| `execution_template` | TEXT | no | Nonblank execution template. |
| `review_template` | TEXT | no | Nonblank review template. |
| `validation_template` | TEXT | no | Nonblank validation template. |
| `remediation_template` | TEXT | no | Nonblank template for the remediator and repair turns. |
| `row_version` | INTEGER | no | Positive optimistic guard, default 1. |
| `created_at_ms` | INTEGER | no | Creation time. |
| `updated_at_ms` | INTEGER | no | Last change time. |

- PK `(id)`.
- FK `(project_id)` → `projects(id)`.
- Index `ux_work_categories_user`: `UNIQUE INDEX ux_work_categories_user ON work_categories(name) WHERE project_id IS NULL`.
- Index `ux_work_categories_project`: `UNIQUE INDEX ux_work_categories_project ON work_categories(project_id, name) WHERE project_id IS NOT NULL`.

## Views

| View | Definition |
| --- | --- |
| `attempt_metered_output` | Output bytes and rows charged to the attempt's producer budget, with repair-round start markers excluded. |
| `open_escalations` | The questions still open: an `escalations` row whose revision is its unclosed task's pending draft |
| `task_details` | Task + newest ready revision + newer pending draft + latest attempt. Derives status, the open escalation, attempts_used, discussion_messages, and new_discussion_messages. |
| `queue_tasks` | task_details with NULL closed_at_ms |
| `history_tasks` | task_details with non-NULL closed_at_ms |
| `current_tasks` | One queue row per project: running attempt first, otherwise smallest order_key among tasks with no open question, otherwise the first that asks |

revision is NULL if none is ready. pending_revision/title/goal show unapproved work separately.
attempt_revision identifies the actual running/historical inputs, even if a newer revision is
approved. Queries explicitly ORDER BY. Commands create task/definition and finish attempt/task
atomically; direct SQL is not the command API.

## Access patterns and sample SQL

Parameters are bound, not interpolated. NULL cursor means first page. Every write recipe
requires input/ownership checks and rollback on errors or unexpected affected-row counts.
Single-statement mutations are fragments of shared commands, not an invitation to bypass
auditing or row-version checks. Never hold a transaction during model/worker execution.

### Projects and queue

Canonicalize native path bytes before registration. Project names are unique, not display-only.

```sql
-- name: register-project
INSERT INTO projects(name, root_path, created_at_ms)
VALUES (:name, :root_path, :now_ms) RETURNING id;
```

```sql
-- name: list-projects
SELECT id, name, root_path FROM projects ORDER BY name, id;
```

Queue paging uses the unique project/order index. Substring search scans candidate rows;
SQLite lowercasing is not full Unicode folding. Mutation invalidates an order cursor: refresh
around the selected task ID. Search/filter never changes execution order.

```sql
-- name: queue-page
SELECT id, row_version, order_key, lifecycle, status, revision_lifecycle, pending_revision, kind, title
FROM queue_tasks WHERE project_id = :project_id
  AND (:after_key IS NULL OR order_key > :after_key)
  AND (:kind IS NULL OR kind = :kind)
  AND (:search = '' OR instr(lower(title), lower(:search)) > 0
       OR instr(CAST(id AS TEXT), :search) > 0)
ORDER BY order_key LIMIT :limit;
```

```sql
-- name: current-task
SELECT id, row_version, lifecycle, status, revision, revision_lifecycle, kind, title, goal,
       pending_revision, pending_title, pending_goal, latest_attempt_id, attempt_revision,
       wait_reason, waiting_since_ms, resume_at_ms, attempts_used, attempt_limit, attempt_timeout_ms
FROM current_tasks WHERE project_id = :project_id;
```

```sql
-- name: history-page
SELECT id, title, lifecycle, order_key, closed_at_ms FROM history_tasks
WHERE project_id = :project_id
  AND (:before_ms IS NULL OR (closed_at_ms, id) < (:before_ms, :before_id))
ORDER BY closed_at_ms DESC, id DESC LIMIT :limit;
```

### Create ordinary planned work and approve it

Capture the first returned ID as :task_id. Choose :order_key through keys_before in the same
immediate transaction; do not invent strings or renumber the queue. Insert the executor if
configured. Trusted planners
can perform creation and approval in one command. Import repeats creation under one transaction.

```sql
-- name: create-task
BEGIN IMMEDIATE;
INSERT INTO tasks(project_id, order_key, lifecycle, origin, created_at_ms, updated_at_ms)
VALUES (:project_id, :order_key, 'new', :origin, :now_ms, :now_ms) RETURNING id;
INSERT INTO task_revisions(task_id, revision, lifecycle, kind, title, goal, created_by_kind, created_by, attempt_limit, attempt_timeout_ms, created_at_ms)
VALUES (:task_id, 1, 'draft', :kind, :title, :goal, :actor_kind, :actor, :attempt_limit, :attempt_timeout_ms, :now_ms);
INSERT INTO acceptance_criteria VALUES (:task_id, 1, 1, :criterion);
INSERT INTO revision_models(task_id, revision, role, provider, model, effort)
SELECT :task_id, 1, 'execution', :executor_provider, :executor_model, :executor_effort
WHERE :executor_provider IS NOT NULL;
INSERT INTO events(project_id, task_id, occurred_at_ms, kind, level, message)
VALUES (:project_id, :task_id, :now_ms, 'task.created', 'info', :message);
COMMIT;
```

Approval validates criteria, executor settings, latest revision, and expected
task version under the write lock. Require one row from each UPDATE. An AI approver is recorded
explicitly; approving a definition is not reporting a successful execution.

```sql
-- name: approve-revision
BEGIN IMMEDIATE;
UPDATE task_revisions SET lifecycle = 'ready', decided_at_ms = :now_ms,
    decided_by_kind = :actor_kind, decided_by = :actor
WHERE task_id = :task_id AND revision = :revision AND lifecycle = 'draft'
RETURNING revision;
UPDATE tasks SET lifecycle = 'ready', row_version = row_version + 1, updated_at_ms = :now_ms
WHERE id = :task_id AND row_version = :expected_version AND lifecycle = 'new'
RETURNING id;
INSERT INTO events(project_id, task_id, occurred_at_ms, kind, level, message)
VALUES (:project_id, :task_id, :now_ms, 'revision.approved', 'info', :message);
COMMIT;
```

### Model settings and attempt history

Never edit a revision already used by an attempt. An executor change copies the definition and
criteria into revision N+1, records the new executor and its
approval, and starts another attempt. The displayed failure remains until execution resumes
or an explicit terminal resolution is chosen; tasks.lifecycle does not duplicate that failure. Do not overwrite attempt N or its configuration.

```sql
-- name: revision-models
SELECT provider, model, effort FROM revision_models
WHERE task_id = :task_id AND revision = :revision AND role = 'execution';
```

```sql
-- name: task-attempts
SELECT a.id, a.number, a.state, a.revision, r.title, r.goal,
       a.failure_category, a.outcome, a.base_commit, a.head_commit, a.report, a.active_ms
FROM attempts a JOIN task_revisions r ON r.task_id = a.task_id AND r.revision = a.revision
WHERE a.task_id = :task_id ORDER BY a.number DESC;
```

```sql
-- name: attempt-steps
SELECT id, ordinal, role, state, session_id, provider, model, effort, invocation,
       command, exit_code, report FROM attempt_steps
WHERE attempt_id = :attempt_id ORDER BY ordinal;
```

### Starting execution and resolving failures

The application resolves and validates the models before starting an attempt.
Database::start_attempt records the start under an immediate transaction, checking current task,
version, readiness, executor presence, criteria, and attempt budget. It creates the attempt and event
and increments the task row version; it does not copy execution state into tasks. wait_attempt
and resume_attempt record timed waits/resumption on the same attempt. These are storage commands,
not a worker runner or permission to bypass future workspace safety checks.

An operator resolution requires a non-running current task, valid actor/reason, and no live
worker. Require exactly one updated row. Keep the failed attempt unchanged. Equivalent commands
can choose failed_skipped or superseded; all terminal tasks retain their order keys.

```sql
-- name: override-failure
BEGIN IMMEDIATE;
UPDATE tasks SET lifecycle = 'succeeded_override', closed_at_ms = :now_ms,
    updated_at_ms = :now_ms, row_version = row_version + 1,
    resolution_reason = :reason, resolved_by_kind = :actor_kind, resolved_by = :actor
WHERE id = :task_id AND row_version = :expected_version AND lifecycle = 'ready'
  AND id IN (SELECT id FROM current_tasks WHERE project_id = :project_id AND status = 'failed')
RETURNING id;
INSERT INTO events(project_id, task_id, occurred_at_ms, kind, level, message)
VALUES (:project_id, :task_id, :now_ms, 'task.override', 'warning', :reason);
COMMIT;
```

Ordinary completion also requires actual automated check evidence, independent review, goal
validation, and current supervisor ownership. After those checks, finish
the attempt and task and append the event in ONE transaction. Do not treat an agent's report
as permission to skip these checks. Failure finishes only the attempt; the view reports failure without copying it onto tasks.

```sql
-- name: finish-success
BEGIN IMMEDIATE;
UPDATE attempts SET state = 'succeeded', finished_at_ms = :now_ms, outcome = :outcome
WHERE id = :attempt_id AND task_id = :task_id AND state = 'running'
  AND execution_token = :execution_token RETURNING id;
UPDATE tasks SET lifecycle = 'succeeded', closed_at_ms = :now_ms,
    updated_at_ms = :now_ms, row_version = row_version + 1
WHERE id = :task_id AND project_id = :project_id AND lifecycle = 'ready'
  AND row_version = :expected_version RETURNING id;
INSERT INTO events(project_id, task_id, attempt_id, occurred_at_ms, kind, level, message)
VALUES (:project_id, :task_id, :attempt_id, :now_ms, 'task.completed', 'info', :outcome);
COMMIT;
```

### Tool checks versus AI validation

Project checks are supervisor-run commands (working directory and timeout are explicit).
Each actual invocation records its command snapshot and result in a check step. Prose criteria
are evaluated by validation steps with criterion_results evidence, not process exit codes.
Changing a project command must not alter the command snapshot in an existing step.

```sql
-- name: project-checks
SELECT id, name, command, working_directory, timeout_ms FROM project_checks
WHERE project_id = :project_id AND enabled = 1 ORDER BY id;
```

```sql
-- name: criterion-evidence
SELECT s.id AS step_id, s.model, s.effort, c.ordinal, c.description, result.state, result.evidence
FROM attempt_steps s
JOIN acceptance_criteria c ON c.task_id = s.task_id AND c.revision = s.revision
LEFT JOIN criterion_results result ON result.step_id = s.id AND result.criterion_ordinal = c.ordinal
WHERE s.attempt_id = :attempt_id AND s.role = 'validation'
ORDER BY s.ordinal, c.ordinal;
```

### Session reuse and project-level planning calls

A retry can reuse the same execution session with a new attempt and invocation=resume. A small
protocol nudge can add a step to the same attempt with invocation=nudge. Review/validation use
separate role-owned conversations. Compatibility and provider resume support must be checked;
fallback to a fresh session is explicit and audited. Never silently reuse another task's session.

```sql
-- name: reusable-sessions
SELECT id, provider, provider_scope, provider_session_id, last_used_at_ms
FROM ai_sessions WHERE project_id = :project_id AND task_id = :task_id AND role = :role
  AND state = 'open' AND provider_session_id IS NOT NULL
ORDER BY last_used_at_ms DESC, id DESC;
```

```sql
-- name: session-attempts
SELECT s.attempt_id, s.ordinal, s.role, s.invocation, s.model, s.effort, s.state
FROM attempt_steps s WHERE s.session_id = :session_id ORDER BY s.id;
```

Goal planning has a project but no task yet. Every provider uses three disjoint input buckets:
input_tokens = **uncached**, cache_read_tokens = cache reads, cache_write_tokens = cache writes.
Total input = their sum. An inclusive provider report is converted by subtracting both cache
buckets; an already-exclusive report is stored directly. usage::TokenUsage implements both
conversions and rejects negative/inconsistent counts. NULL means unreported; known absence
is zero. If conversion lacks a required counter, uncached input remains unknown, never guessed.
Provider adapters are not connected yet; they must use this normalization contract.

```sql
-- name: start-planning-call
INSERT INTO model_calls(project_id, role, provider, model, effort, request_key, state, started_at_ms)
VALUES (:project_id, 'planning', :provider, :model, :effort, :request_key, 'running', :now_ms)
RETURNING id;
```

```sql
-- name: finish-model-call
UPDATE model_calls SET state = 'succeeded', finished_at_ms = :now_ms,
    input_tokens = :input_tokens, cache_read_tokens = :cache_read_tokens,
    cache_write_tokens = :cache_write_tokens, output_tokens = :output_tokens,
    cost_microusd = :cost_microusd
WHERE id = :call_id AND state = 'running' RETURNING id;
```

### Events, output, questions, and retained artifacts

Use cursor indexes rather than OFFSET or timestamps. Batch output writes (target roughly
250 ms, with immediate terminal flush); FULL synchronization is not a per-line logging strategy.
The shared retention command previews logical content bytes and candidates before applying.
Cleanup runs under SQLite write transactions and is deferred while any project attempt or
provider call is live. Terminal attempts on closed tasks older than the configured age
are eligible; already admitted cleanup remains eligible if the policy increases. It removes generated check transcripts beneath the pinned instance state
directory and stored output rows, leaving task history, reports, verdicts, usage and explicit
pruning markers. Partial output removal is labeled with its removed byte count in History and
CLI until the completed marker is written. It commits artifact pruning intent before unlinking; interrupted or partly
failed cleanup remains visible and can reconcile files already removed on the next apply.
The minimum age is a hard floor. When closed evidence younger than the minimum, evidence referenced by reused checks or evidence of open work keeps the instance over its budget, cleanup deletes nothing more; the preview and the runner report the bytes protected by age, by references and by open work, and the runner stops launching new work until capacity is raised or the evidence ages out.
Each apply limits file, output-row and directory work; its receipt reports the bytes and
attempts processed in that call. Further applies resume the remaining work.
New databases enable `auto_vacuum=INCREMENTAL`. A database created with auto_vacuum off cannot shrink after deletions. At the runner's safe point ktask converts it once with `PRAGMA auto_vacuum=INCREMENTAL; VACUUM`, but only when no attempt, provider call, evidence pin or artifact reservation is live anywhere in the instance and the state filesystem has about three times the database and WAL size free. Otherwise the Storage preview states that the SQLite file cannot shrink and why the conversion is deferred. The conversion is optional and never blocks work: SQLite also needs room for the copy in its temporary directory (`SQLITE_TMPDIR`, `TMPDIR`, `/var/tmp`, `/usr/tmp` or `/tmp`), and a lack of space there defers it with the directory named. A failed VACUUM is logged to the runner log, shown in the preview and not retried by that process; the queue proceeds to housekeeping and launch.

Empty generated step and attempt directories are removed only for eligible attempts with no
artifact reservation. The bounded `evidence_sweep` cursor revisits interrupted publications
even when they left no artifact row; retained files keep their directories.

```sql
-- name: event-tail
SELECT id, task_id, attempt_id, kind, level, message FROM events
WHERE project_id = :project_id AND id > :after_event_id ORDER BY id LIMIT :limit;
```

```sql
-- name: output-tail
SELECT sequence, stream, content FROM attempt_output
WHERE attempt_id = :attempt_id AND sequence > :after_sequence ORDER BY sequence LIMIT :limit;
```

```sql
-- name: open-questions
SELECT id, escalation FROM queue_tasks
WHERE project_id = :project_id AND escalation IS NOT NULL ORDER BY order_key;
```

```sql
-- name: attempt-artifacts
SELECT id, name, media_type, relative_path, size_bytes, checksum_sha256, source_tree, pruned_at_ms
FROM artifacts WHERE attempt_id = :attempt_id ORDER BY id;
```

### Statistics and export

The Stats screen and `ktask stats` read `application::stats`, which derives every figure from
`attempts`, `attempt_steps`, `model_calls`, `events`, `owner_interventions`, `owner_waits`,
`attempt_progress`, `direction_calls`, `failure_causes` and `task_lifecycle_events`. A delivered
task has a succeeded attempt and is not cancelled, superseded or deleted. Per task, work, checks
and review are the durations of its execution and remediation, check, and review and validation
steps; waits come from the attempt's `attempt.waiting`/`attempt.paused` events; idle is the
attempt's wall time less waits and steps, never below zero. A step without an end time and a call
without a cost add nothing and are counted in the report's `missing` notes.

Aggregate relations separately to avoid multiplying costs across steps/checks. Project calls
include planning before task creation. Unknown-cost calls remain visible, not silently free.

```sql
-- name: token-totals
SELECT coalesce(sum(input_tokens + cache_read_tokens + cache_write_tokens), 0) AS known_total_input,
       count(*) FILTER (WHERE input_tokens IS NULL OR cache_read_tokens IS NULL
                              OR cache_write_tokens IS NULL) AS unreported_input_calls
FROM model_calls WHERE project_id = :project_id;
```

The known total includes only calls with all input buckets reported. Always display the
unreported-call count alongside it; missing usage is not zero usage.

```sql
-- name: project-statistics
WITH work AS (
  SELECT count(*) AS tasks, count(*) FILTER (WHERE closed_at_ms IS NULL) AS queued,
    count(*) FILTER (WHERE lifecycle = 'succeeded') AS succeeded,
    count(*) FILTER (WHERE lifecycle = 'succeeded_override') AS overridden,
    count(*) FILTER (WHERE lifecycle = 'failed_skipped') AS skipped
  FROM tasks WHERE project_id = :project_id
), runs AS (
  SELECT count(*) FILTER (WHERE state = 'failed') AS failures, coalesce(sum(active_ms), 0) AS active_ms
  FROM attempts WHERE project_id = :project_id
), usage AS (
  SELECT coalesce(sum(cost_microusd), 0) AS known_cost_microusd,
    count(*) FILTER (WHERE cost_microusd IS NULL) AS unreported_calls
  FROM model_calls WHERE project_id = :project_id
)
SELECT * FROM work CROSS JOIN runs CROSS JOIN usage;
```

Export under a read transaction. Group repeated criteria by task ID. This is a definition
export, not a database backup; a full portable task format must also include revision_models.

```sql
-- name: export-definitions
SELECT t.id, t.order_key, t.lifecycle, t.revision, t.kind, t.title, t.goal, c.ordinal, c.description
FROM task_details t LEFT JOIN acceptance_criteria c ON c.task_id = t.id AND c.revision = t.revision
WHERE t.project_id = :project_id
  AND (:scope = 'all' OR (:scope = 'queue' AND t.closed_at_ms IS NULL)
       OR (:scope = 'history' AND t.closed_at_ms IS NOT NULL))
ORDER BY t.order_key, c.ordinal;
```

## Workspace and session requirements

The implemented Linux supervisor uses kernel repository/worker leases, not SQL process guesses.
It requires a clean Git baseline for new work, preserves failed/paused changes for same-task retries,
and commits verified success before advancing. A guardian stops/reaps descendants and removes owned
TMPDIR before releasing the worker lease. It also shuts workers down on supervisor EOF/crash.
Never reset/delete user work to satisfy cleanup. Installed production supervises source builds;
development and tests use independent application roots/private test checkouts.

Codex sessions are reused only for matching project/task/role/provider/scope/model/effort. Attempts
pin revisions; pause and rate-limit resumption retain the attempt. For rate limits, the attempt
waits until the provider's named reset time or uses a capped backoff. The run resumes automatically
when eligible unless the owner has paused it.
Waiting time is excluded from active time. Infrastructure failures do not spend the coding budget.
Execution/remediation, supervisor checks, independent review and validation create separate steps.
Structured criterion evidence is required before success; process exit zero alone is insufficient.

## Schema initialization and implementation boundary

0001 is the sole, unreleased V1 definition. There is no historical conversion path, legacy check
role, migration origin, or nullable handoff placeholder. Keep design edits in 0001 until release.
Existing incompatible development databases are rejected, never silently reset or converted.
No database file is deleted by initialization.

Normal connections use FK enforcement, WAL, FULL synchronization, and a bounded busy timeout.
Schema application is atomic and checked with foreign_key_check. The generic migration loader
remains for future released upgrades; its tests use synthetic changes, not fictitious mk3 history.

Implemented: schema initialization, ordering, execution-record guards, token normalization,
and TUI persistence through `application::Service`. Commands atomically create tasks/revisions,
approve/reject drafts, move, stop, mark done, cancel, supersede, copy to queue, and import
definitions. Edits require the version captured when the form opened. Stale edits
fail without overwriting newer data; windows refresh on external SQLite commits.

The canonical working directory selects a project; its name defaults to the directory name.
`--project-name NAME` resolves a name collision when registering a new root. Each executable
still owns its separate instance database. Normal startup does not seed tasks or model settings.
The TUI is a read projection, never a database payload. Snapshot reads use one transaction;
attempt inputs and evidence remain immutable when resolving or revising tasks. Human completion
does not fabricate an AI attempt. Deletion is a retained `deleted` row, hidden from Queue/History;
the immediate Undo command restores it with a version check and a running-current order guard.

The task CLI reuses these commands and version guards, with explicit human/AI attribution.
Its read commands select an existing project; add/import can register one. Deleted rows remain
inspectable/restorable by ID within their project. JSON is an API representation, not storage.

`--demo` retains session-only fixtures and never opens SQLite. Real orchestration uses the same
schema without changes. CLI/TUI request controls; only the supervisor finalizes running attempts
after worker cleanup. Check commands and defaults are configured through shared application commands.
Still not connected: other providers.

Documentation tests check every table/column/PK/FK/index and ERD relationship against SQLite,
prepare all SQL examples, and execute representative workflows. Run make check.
