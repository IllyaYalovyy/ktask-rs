# ktask RS

A TUI-first workspace for supervising AI coding tasks.

Define the outcome, constraints, and observable success criteria. A capable execution model
handles investigation, design, implementation, and verification within the task. Configure
models for independent review and remediation. Planning stays brief; separate specs
and task breakdown are optional. Missing implementation details are for the executor to resolve,
with human questions reserved for consequential product decisions.

Requires Linux, Rust 1.97+, Git and a terminal. AI execution requires at least one authenticated
agent CLI: Codex (tested with 0.163.0), Claude Code (`claude`, tested with 2.1.305) or OpenCode
(`opencode`, tested with 1.19.3). Each role may use a different provider. Start with `cargo run --locked`; run checks with `make check`.
To configure ktask, see [Configure ktask](#configure-ktask).
An interactive agent works with ktask through the CLI: `ktask guide` prints the commands and
their JSON contracts.

| Instance | Start | App directory under each XDG root |
| --- | --- | --- |
| Development | `cargo run --locked` | `ktask-dev/` |
| Installed | `ktask` (install explicitly with `make install`) | `ktask/` |

Two tiny executable entry points select the instance; both use the same application code.
Build profile, working directory, renaming the binary, and inherited environment cannot switch it.
Ordinary builds never update the installed executable. `--paths` shows the executable and
config, state, data, cache, and runtime locations; the header identifies the instance.

A blocked task goes to its remediator before it asks the owner. The remediator inspects the
machine and task discussion, then accepts an available prerequisite, removes or relaxes an
unjustified requirement, installs and verifies without privileges using Git-ignored locations
inside the project, or asks the owner for one exact command or step and explains which versions
work. Host setup stays with the owner. A failed remediator call pauses the attempt with the
reason, and Resume asks it again.

## Screenshots

![Current task with workflow stages, activity, and task brief](docs/screenshots/current-task.png)

![Task history with attempt times, usage, and details for the selected task](docs/screenshots/task-history.png)

## Questions for you

Nothing waits on you. An agent asks only what the code, History, knowledge, docs and the
discussion cannot settle. Whether the worker, the final judge, the remediator or the planner
asks, it is one message in the task's discussion with the concern and a single question. The
task returns to Draft with its work saved as a git stash, and the queue goes on with the next
task. Current shows `#N asks you:` with the question; press `w` or click **Reply**, or run
`ktask discussion ID reply TOPIC 'TEXT'`. Your reply is all it needs: the planning model revises
the task from it and marks it ready.

## Earlier decisions

Before a task runs, the planning model checks it against done work, `AGENTS.md`,
`docs/USECASES.md`, knowledge and the task's discussion. A deliberate change of direction gains
a criterion to update everything that states the old behaviour, a reversal by mistake is revised
away, and only what the agents cannot tell becomes a question. Task Details shows the decision
and its evidence. Queue review does the same for commits to those two documents made outside
ktask and files a draft to reconcile each contradiction
([user flows](docs/USECASES.md#earlier-decisions)).

Scratch files belong to one run and are removed on exit. After a crash or forced kill,
the next launch reclaims abandoned scratch directories; ownership locks protect live runs.
If an abandoned tree still contains a mounted filesystem, ktask defers it until the mount
is released. The latest reclamation error is saved in `last-reclamation-error.log` beside
the scratch directories.
Tests use private homes and app roots under `$TMPDIR/ktask-test-scratch/` (system temporary
directory when unset), cleaned on success or panic. The next test reclaims crash debris.

The TUI opens **Current Task**, with separate **Projects**, **Queue**, **History**, and
**Configuration** screens. The **About** dialog opens from **Configuration**.
Normal startup opens real SQLite tasks for the current directory.
**Projects** lists every project of the instance with its state, queue size and
current task; Enter opens one in the same terminal, and each project keeps its own queue,
background runner and place on screen. Started in a directory that is not a project, while
other projects exist, the TUI opens **Projects** and registers nothing until **n Add this
folder**; `--project DIR` and the first project of an instance register as before.
`ktask projects` prints the same list from any directory.
On **Projects**, **m Move** points the selected project at another existing folder after you
moved or cloned its repository (`ktask project-move ID DIR`); tasks, history and settings
follow it and ktask moves no files. **D Delete** (`ktask project-delete ID --confirm NAME`)
is permanent: after you type the project's exact name it deletes every task, attempt, output,
evidence and setting of that project and ktask's own files for it, and touches nothing in the
project's folder. Both are refused while the project's runner is alive; the TUI does not
delete the project it has open.
A new project starts empty; changes save immediately, including after a forced exit.
The project name defaults to the directory name. For a new directory with a name already in
use, launch with `--project-name UNIQUE_NAME`. Each instance retains its own database.

Click tabs, rows, buttons, and form fields; use the wheel to scroll. `0`–`5` or `Tab`
switches screens (`0` is **Projects**); `j/k`, arrows, `PgUp/PgDn`, and `Home/End`
navigate. The action line shows the applicable commands that fit, starting with the selected
item's most useful actions and then the screen's actions. **F8 More** appears when commands
remain. Click it or press `F8` to open a popup grouped by task, screen, and ktask actions.
Choose a command with its displayed shortcut, the arrows and Enter, or a click. Esc and
`F8` close the popup. You can also use shortcuts directly from the screen. `?` shows shortcuts.

**Current Task** leads with the situation: one line says what is happening and which action it
calls for, and the action bar lists that action first. An open question shows as one sentence,
with Reply first. The workflow shows the current stage, who acts next, and what sent work back for
repair. Press `g` or click **Path** in Current Task or History for stage timings, earlier attempts,
and the source of any reused checks. Press `o` or click **o Log** or **o Report** to open the
corresponding pane and switch between Log and Report.
Press Enter for task details, including models and token usage. Activity shows events for the
current task and `l` opens all events.

The task state determines which commands appear. The action line shows a task's ID once,
before the actions that apply to it.

| State | Actions |
| --- | --- |
| Draft | `v` Approve, `n` Reject, `e` Edit, `m` Move, `D` Mark done |
| Pending | `r` Run, `e` Edit, `m` Move, `x` Cancel, `R` Supersede, `D` Mark done |
| Running (also while waiting for a provider limit) | `p` Pause, `s` Stop, `D` Mark done |
| Paused | `r` Resume, `e` Edit, `s` Stop, `D` Mark done |
| Failed | `r` Retry, `e` Edit, `s` Stop, `D` Mark done |
| Done, Cancelled, Superseded | `C` Copy to queue (History) |

**Stop** returns a live task to Pending: the worker stops, the attempt ends, and uncommitted
changes are saved as the git stash `ktask: task #N attempt #M`; the next Run starts fresh with
full limits. **Retry** keeps the code, continues from the checks and restarts the limits.
**Mark done** is your verdict from any unfinished state. A queue run persists the owner's
intent to continue. While a supervisor owns the project, its remediator diagnoses failures
and gives repairs to the execution worker. If the supervisor crashes, the instance observer
waits for its leases to clear and resumes the recorded work. If the supervisor hands off an
unresolved failure, the observer can request one independent, read-only second opinion on
that evidence. A new plan returns to the worker through the same checks, review, validation,
and repair budget. Both roles share the history of repairs already tried. If storage or a
startup check delays an approved repair, the worker can pick it up on the next Run. When
the repair creates files needed for Git preparation, the supervisor checks the resulting
tree against the worker's recorded changes before continuing delivery.

The observer retries temporary startup conditions such as an ongoing Git operation. It routes
project setup blockers, including missing Git identity, to the remediator. Local dependency
probes preserve exit status and diagnostics through cleanup. Pause, Stop and completion of a task
marked Stop after withdraw permission to continue.

Workers do not get to ask for permission. Review and validation run in a read-only sandbox by
design and are told so; every role is told that permissions, sandbox limits and tooling are never
questions for the owner. A worker that still returns `blocked` is nudged once, in the same
session, to decide on its own. Only a repeated product question reaches you, as above; a reviewer that
refuses to decide twice stops the task as a protocol failure, which spends no budget.

The judges hold a fixed bar. Review judges the diff against Clean Code: intention-revealing
names, small single-purpose functions, no duplication of what the project already has, no dead
or commented-out code, comments only where code cannot speak, consistent structure, tests kept
fast, independent and intact, no scope creep, and the code at least as clean as before.
Validation judges the evidence: every configured check ran and exited zero, nothing was skipped,
ignored, removed or weakened, and each criterion has proof. Both read; neither runs anything.

Reviewers only advise. Their findings go to the **final judge**, the validation turn, which
validates every criterion and gives each finding one severity. **Dropped** is a finding that is
not real, not proven by evidence, a matter of taste, or hardening and edge cases beyond the
criteria: the judge records a one-line reason, and it never blocks, never costs a round and is
never filed. Later reviewers and judges of the same task see every dropped finding, across
rounds, attempts and restarts, and one raised again without new evidence is dropped again.
**Critical** is a blocker, and only these block: a required check fails, a mandatory criterion
is concretely unmet, the task caused a regression, or changed code can lose or corrupt user
data or break security. It goes back to the worker as a fix round, stated as the requirement,
the trigger, the evidence and the outcome required; a reviewer's suggested fix is passed on as
optional, and the worker may meet the outcome by any smaller change, including deleting the
code that causes it. When nothing blocks and every check and criterion passes, the task is
accepted without another review cycle. **Deferred** is real but out of scope (pre-existing,
untouched code, a wider refactor): it is filed
once as a draft at the end of the queue for you to approve, or names the open task that already
covers it, and never blocks the task. **Minor** is real but too small to block: each minor
finding of the verdict that accepts a task is filed as a draft of its own. Every filed finding
is one task for one problem. Its title is `[finding #N] ` and the problem in one line, where N
is the task it was found in; its description says where the problem is, what happens if it
stays, and the options to fix it. A finding the judge cannot state in one such line is kept in
the task's record and not filed.

Every verdict of the final judge, from round 1 on, ends with a **direction call** and its
evidence: is the work getting closer to done, and is this the right direction? The judge
compares the round with the earlier ones, which ktask lists for it. The call is *improving*
(fewer or smaller blockers, more criteria met, the change not growing without reason) or *not
improving*: the same behaviour is blocked again, even on a new edge case; the last repair
created new blockers; the change keeps growing after the first passing check; or the approach
duplicates a tool or component that already owns the behaviour (Cargo, the shell, an existing
module). A call that is not improving is a **redirect** with a plan: what to drop, the different
approach, which existing component owns the behaviour, and how to prove it. The worker's next
round follows the plan and may delete or replace its earlier code, and the reviewers then judge
the new approach against the criteria. A redirect is an ordinary repair round: it costs a round
and does not mark the task remediated. When the only better direction would change an explicit
requirement, the judge asks you one question instead, naming the smaller alternative and its
cost. Calls are stored per round with the task,
so they carry across attempts, restarts and replans, and Current shows them: a redirect in the
Workflow rail, every call in Activity, and the redirect rounds in the attempt's path.

Checks are mechanical and cost no tokens. Before a task's first agent turn the supervisor runs
the project checks on its clean starting commit. A red start is the project's problem, not the
task's, and spends no repair round: the worker gets one turn that only disables flaky tests,
the remediator settles anything else, and the worker then implements the task. When a check
fails after work, the worker receives the project’s reported diagnostics
or a short excerpt of the captured output, with a link to the full transcript. The worker keeps fixing for
as long as the task has repair rounds; at round ten the remediator takes over. A worker that
can neither fix the failure within its task nor disable it as flaky, such as a deterministic
failure in code the task did not touch, says so instead of editing unrelated code, and the
remediator takes over at once.

A flaky test never sends a task to the remediator. A test is flaky when the task did not add or
change it and it is shown to fail intermittently: it passed on the same or an equivalent tree,
or its failure is timing or ordering. The worker (or the remediator, when it is already working
on the task) disables that test and nothing else, never product code, golden files or other
tests, with `#[ignore = "Flaky: <how it fails>; see #N"]`, files one draft titled
`[finding #T] <test> fails intermittently and is disabled` that says where the test is, how it
failed with the evidence, and the options (make it stable, or delete it if what it covers is
proven elsewhere), and carries on. When an open task already covers the test, nothing is filed
and the reason names that task. A test the task added or changed that fails intermittently is a
blocker to fix, never to disable. Reviewers and the final judge check every disable: the test is
untouched by the task, the follow-up exists and nothing else is ignored.

Fewer passed or more
ignored tests reach the final judge as a supervisor advisory: a signal to investigate, never an
automatic finding.
Provider and process-launch failures retain bounded retries and the infrastructure failure limit.
`ktask stats` reports
cost to result (time, new and cached tokens, repair rounds) per delivered task by execution
model.

**Stats** answers where time and money go, for the open project or, with `ktask stats --all` and
`S` on Projects, for every project of the instance. The Stats screen is reached with `S` (or the
`S Stats` button) from every screen; `Esc` returns. `s` switches between this project and all
projects, `←`/`→` (or `m`, or a click on a name) change the page, and `↑↓`, `PgUp`/`PgDn`, the
wheel or a click select a row. Each page keeps its own selection and scroll. The pages are
**Totals**, then the delivered tasks broken down **by project, model and role, category, ktask
version, prompt hash and week**, then the **top five time sinks** and **failure causes** ranked by
hours and cost lost, and the **repair rounds**. Per delivered task each group shows cost, time
split into work (execution and remediation turns), checks, review (review and validation turns),
waits (rate limits and pauses inside an attempt) and idle (the rest of the attempt), owner
interventions and owner wait, escaped defects (delivered tasks named by a task titled `Revert #N` filed after their delivery;
ktask reads no git history and records no reopens, so those are listed as missing),
the remediation rate and the repair rounds. A task is delivered when an attempt of it succeeded
and it is not cancelled, superseded or deleted. A model, version or prompt group counts the steps
and calls of that value only; the waits, idle time and owner figures of such a group are those of
the whole task. Repair rounds show how many tasks reached each round and the share delivered in
it; further rounds **stop paying off** at the first round from 2 where fewer than a fifth of at
least five tasks that reached it were delivered in it. They also show time and cost after a
delivered task's first passing project check, and the final judge's direction calls by kind.
Every number comes from recorded attempts, steps, calls and events. A figure the records cannot
give is left out and named under Missing data (steps with no end time, calls that reported no
cost, reverts made outside the queue, lines changed and repeated findings in repair rounds, which
are not recorded). `stats --json` and the screen render one value: `data.report` carries
`total`, `breakdowns` (one per dimension, each group with `total` and `per_task`), `time_sinks`,
`failure_causes`, `escaped`, `payoff`, `limits`, `summary` and `missing`; `--all` also carries
`scope`, `projects` and `tasks`.
It also measures owner effort: `show --json` carries `interventions` (actions a human owner
took) and `owner_wait_ms` (time work waited on the owner) for the task and each attempt, and
`stats --json` carries both totals plus `owner_effort_per_delivered_task` (`tasks`, and the
average `interventions` and `owner_wait_ms`, null until a task is delivered). Actions issued
with `--actor-kind ai` are not counted.

The **factory report** turns these figures into improvements. After every N delivered tasks of
all projects (`ktask report interval N`, 25 by default) the instance observer has the planner
write one screen from the stats: what changed since the previous report, the three costliest
traps or bottlenecks, and whether earlier improvement tasks moved their metric. A trap's cost is
the measured one of the time sink or failure cause it names, never the planner's number. The
report files at most three improvement tasks, one problem each, as drafts at the end of the
queue of the project that owns the problem (a problem of ktask itself goes to the registered
project holding ktask's source); each names its metric (a per-task figure of the Stats screen),
the baseline ktask measured and the expected result, and the planner's review approves or holds
it like any other task. It files nothing without a measured cost, nothing an open task already
states or an open improvement of the same metric covers. A later report measures each delivered
improvement over at least three tasks of its project delivered after it: moved (5% or more
better), did not move or got worse, the last two with a proposal to revert it. Writing a report
never stops or delays a task; a failed one is recorded and tried again at the next threshold.
`ktask report list`, `report show [ID]` and the Stats screen's Totals page (a row per report and
its traps, filed tasks and payoff) show them; `report run` writes a due one at once.

The **remediator** takes over when the normal loop does not finish: blockers remain after ten
repair rounds, checks keep failing, or an attempt failed. It is a turn of the remediation model
with write access (it can read, build, run tests and edit) and returns one judgment: **accept**
(the goal is met; the task completes with the current worktree), **fixed** (it repaired the
work itself; the supervisor reruns the checks and a pass completes the task), **repair** (back to the worker with a concrete plan and at least three more rounds), a
rewritten task when the definition itself is wrong, prerequisite tasks inserted before it, or
one clear question for the owner. A rewrite or insertion ends that attempt as
interrupted, spending no budget, and the queue continues on the new plan. Work the remediator
accepts or fixes before the final judge has ruled on it, because the checks kept failing, is
reviewed and judged before it completes. With any judgment the remediator may list out-of-scope
problems it verified; each is filed once as a draft at the end of the queue. The remediator gets
three decided turns per task since the last Run or Retry (a question does not count); then the
task stops with "Remediation did not finish the task" and you decide.
History shows `!` beside a task's status when the remediator took over. The marker appears only
in History and requires a decision from a completed writable remediator turn in any attempt of
the task. A read-only diagnosis alone leaves the task unmarked.
Forms support paste, cursor editing, `Ctrl-A` to clear, `Ctrl-S` to apply, and `Esc` to cancel.
In task forms, `Ctrl-T` switches between task text and Task settings. In Goal and Acceptance
criteria, the arrow keys move the cursor, `PgUp`/`PgDn` or the mouse wheel page through the text,
and `Enter` adds a line. Enter one acceptance criterion per line. `Ctrl-A` clears the entire field.
Insertion/move dialogs offer Earlier/Later buttons (`Alt-Up/Down`) and show neighboring IDs.
Mouse can be disabled in Configuration; keyboard controls always remain available.

Real operations: add/edit, per-role provider/model/effort and limits, draft approval/rejection,
fractional ordering, stop, mark done, cancel, supersede, copy to queue, history/events,
and disk import/export. SQL and validation live in shared transactional application commands,
not the TUI. Concurrent stale edits fail without overwriting data; other windows refresh.
New AI tasks pin the project's effective models. **Models** accepts `provider/model`, optional
effort, and limits: `codex/gpt-6-sol`, `claude/sonnet` (or just `claude`, which means Sonnet),
`opencode/anthropic/claude-sonnet-5-5` (OpenCode keeps its own `vendor/model`). Saving makes a new approved revision; previous attempts keep their inputs.
In **Configuration**, use Left and Right or click a tab to choose **This project**,
**Defaults for new projects**, or **Shared instance**. Browse with Up and Down, Page Up and
Page Down, or the mouse wheel. Select a setting and press Enter or click **Enter Edit**.
Model, resource limit, and template rows identify the sources of their effective values.
Git delivery defaults to **Direct push**. ktask discovers the remote and base branch from the
repository at registration. It fetches the configured target, prepares that branch in the
registered checkout, and pushes the verified checkpoint by object ID. **Pull request** creates one project branch from the base,
keeps queued tasks on it, and creates or updates one PR through `gh`. The branch is private to
the configured project and remote; ktask refuses to adopt a branch or remote tip it does not own.
The fetch and push URLs must match. No force push is used for Direct; the PR branch uses an exact
lease against its recorded owned tip when a rebase must rewrite it. `gh` must be installed for PR
delivery. A branch matching the remote base creates no empty PR. Direct delivery retains
the original local tip under a recovery ref while verifying from the fetched base. At the end
of execution, ktask restores the original checkout and rejoins local history when Git can
merge it cleanly. A conflicting tip remains recoverable at the ref named in the runner log.

When the remote base advances, the supervisor rebases its checkpoint and reruns project checks,
independent review and validation before pushing. A content conflict goes straight to the
worker as a fix round, retaining the same attempt and ten-round limit. Pause preserves
the rebase and edited files; resume continues them. Network steps have bounded retries and keep
their delivery intent if they stop. Remote synchronization accepts at most six changing targets
per attempt, separately from coding repair rounds. Resume and automatic replans retain that
bound. After exhaustion, wait for remote writers to settle, Stop the task, then Run to retain
the checkpoint and start a fresh bounded synchronization batch. CLI `delivery` reports the versioned configuration; for
example `ktask delivery --mode pr --remote origin --base main --if-version 0`.
Configuration → Storage previews retained output and check transcript bytes, sets the age
of completed work eligible for cleanup, and applies cleanup after review. History marks
pruned content; live work and unresolved failures retain their evidence.
Configuration → Build cache (`b`) shows the registered folder and lets you enable a
project-owned maintenance command. Maintenance starts off. See
[Project build caches](docs/RESOURCE_LIMITS.md#project-build-caches).
Mouse and planner approval preferences persist per project and instance.
Break down uses the configured planning model and previews ordinary subtasks before applying them.

Agent execution, shell checks, independent AI review/validation, and bounded remediation are real.
AI task breakdown uses the planning model. Normal mode never simulates
success or creates fake attempts. Use `cargo run --locked -- --demo` to explore
the isolated simulator: 120 queued/current and 120 historical tasks, no SQLite access.

Implemented in the simulator: execution/pause/retry, stop, mark done, cancel, supersede, copy to
queue, revision approval, executor settings and limits, timed waits, workspace handoffs, AI
questions, queue management, search/filter, history/attempts, statistics,
settings, and import/export previews. Continue queue is the default: the supervisor keeps taking
the next task, past one that asks a question, and stops only for an approval, Human work, or an
exhausted budget.
Insertion before current is allowed unless it is running.

Try **r Retry**, **s Stop** and **D Mark done** on the initial failure. Configuration controls
whether planner changes need approval. **Models** edits a task's executor and limits.
Attempts retain their original inputs and sessions. **Events** opens the full activity feed.
Guided, Empty, Waits, and Approvals datasets exercise interventions, timed waits, and approval.
Configuration can fail the next simulated cleanup; a blocked start preserves work and creates
no attempt. Long forms support Tab and mouse **Fields −/+** controls at 70×22.

In `--demo`, task/settings changes last only for the session. Import/export uses **in-memory demo
files**, not disk: `/demo/import.tsv` is valid and `/demo/invalid.tsv` exercises errors.
An exported `/demo/*.tsv` file includes model/effort settings and limits and can be imported
again during the same session. These are definition exports, not history backups.
Normal import/export reads and writes **real files**. Escaped TSV preserves acceptance criteria,
work category, review lenses, the executor's provider/model/effort, and limits. Oversight columns
are blank on export and ignored on import. Exports that include repeat checks use
`ktask-tasks-v5`. Single-run definitions still export as v4. Versions v1 through v5 import.
Imports preview and commit
as one batch; exports replace files atomically after confirmation. These are definition exports,
not history backups. Relative file paths use the invocation working directory. Files are limited to 4 MiB
on import. Demo files are not interchangeable with this format.

The durable [SQLite schema and migration layer](docs/STORAGE.md) never saves demo fixtures
or resets an existing application database. Restart after rebuilding.
The unreleased V1 schema includes separate task/revision/attempt lifecycles, fractional queue
ordering, per-role model/optional effort, sessions, timed waits, and attempt/time limits.
Execution status is derived only from attempts; rejected revisions do not replace ready ones.
Input tokens are normalized to uncached input across providers. Schema design edits stay in 0001.
The supervisor records sessions, normalized usage, checks and criterion evidence in these tables.

- [Vision](docs/VISION.md)
- [User flows](docs/USECASES.md)
- `src/app.rs`: view state and input; `src/backend.rs`: the workspace interface screens use
- `src/application/`: typed shared commands, transactional SQL, snapshots, definition transfer
- `src/cli/`: argument parsing, shared command calls, human/JSON output (no SQL)
- `src/runner/`: supervisor, agent prompts, process guardian, Git checkpoints
- `src/runner/provider/`: Codex, Claude Code and OpenCode launch arguments and event parsing
- `src/persistent.rs`: the SQLite workspace: TUI forms → commands → refreshed projections
- `src/application/stats.rs`, `src/stats_ui.rs`, `src/ui/stats.rs`: the Stats screen and
  `ktask stats`: one report read from the records, one rendering
- `src/application/factory.rs`, `src/runner/report.rs`: the factory report, its filings and the
  payoff check of earlier improvements
- `src/projects.rs`, `src/application/overview.rs`: the Projects screen, project switching
  and the cross-project read query behind it and `ktask projects`
- `src/application/registry.rs`: moving a project to another folder and deleting one
- `src/demo.rs`, `src/mock.rs`: the `--demo` workspace and its deterministic fake tasks
- `src/ui/`: terminal layout: frame chrome, Current, Queue/History, dialogs, text fitting
- `src/presentation.rs`: terminal read projections and formatters; `task_text` renders tasks
- `tests/golden/`, `tests/support/{screens,golden,gate,normalise}.rs`, `examples/screens.rs`: the
  [golden screen set](#golden-screens), how tests record it and the gate that compares it
- `tests/cases/workflows.rs`: real-binary mouse and keyboard interaction tests
- `tests/cases/lifecycle.rs`: revised approval, models, resolutions, waits, and handoff flows
- `tests/cases/persistence.rs`: durable terminal flows, restart, conflicts, disk transfer, isolation
- `tests/cases/cli.rs`: real-binary CLI contracts, concurrent writers, and live TUI interoperation

Run `make check` for formatting, Clippy, dependency licences and sources (`cargo deny`),
terminal flows, golden screens, storage/migrations, isolation, cleanup, and build checks.
`make audit` asks the RustSec database for vulnerable or unmaintained dependencies; it needs
the network, so it is separate. `make golden` regenerates the golden screens.
The normal tests use deterministic provider processes; the opt-in live test uses authenticated Codex.

## Configure ktask

Settings live at three levels. A lower level overrides the one above it:

| Level | Applies to | Set it with |
| --- | --- | --- |
| 1. Global | Role models: every project without its own override. Other defaults: copied into a project when it is registered | `ktask model-default --new-projects`, `ktask defaults`, `ktask profile default`; TUI Configuration → **u User defaults** |
| 2. Project | One Git repository | `ktask init`, `check-set`, `model-default`, `profile select`, `delivery`; TUI Configuration |
| 3. Task | One task | `ktask add` / `ktask edit` flags; TUI task form and **Models** |

Install once with `make install` (puts `ktask` in `~/.cargo/bin`). Execution also needs
bubblewrap (`bwrap`) and a signed-in agent CLI. Run every command inside a project directory or pass
`--project DIR`; `model-default`, `defaults` and `profile` register the current directory as a
project if it is not one, so run them inside your first real project. `ktask` and `ktask-dev`
keep separate settings.

### 1. Global configuration

**Built-in role models.** Every fresh instance starts with Claude Opus for planning and review,
Sonnet for execution and validation, and Fable for remediation, all at high effort.
The `ops` role uses Claude Haiku with no effort setting.
A new task pins its executor when its revision is created. Review, validation and remediation
use the project's current defaults. Use `model-default` to override a role:

```sh
ktask model-default review --provider codex --model gpt-6.2-astra --effort high --new-projects
```

`--new-projects` also sets the current project's override. Use `ktask profile inherit --all`
to return a project to its selected profile and shared defaults.

To reuse one set of roles across projects, save it as a named profile and make it the global
default (`profile create --model ROLE=PROVIDER/MODEL` also works; a profile a project selects
cannot be deleted; TUI: Configuration → **f Profiles**):

```sh
ktask profile create Anthropic --from-project   # capture this project's roles as they are
ktask profile default Anthropic                 # new projects start with it (or --none)
```

**Other defaults.** These are copied into a project when it is registered:

```sh
ktask defaults --agent-network on --check-before-task on --check-timeout-ms 3600000 \
    --planner-approval automatic --delivery-mode direct  # all options optional
ktask defaults           # show the saved defaults and what they would change in this project
ktask defaults --apply   # apply them to an existing project
```

The project where you ran these commands was registered before the settings were saved, so run
`ktask defaults --apply` there once; it also applies the default profile and keeps the project's
check commands, remote and base branch. Those three are never global.

When a Makefile also defines `quick-check` or `check-quick`, registration saves it as a quick check.
Full checks default to 60 minutes. Use `check-set NAME --command CMD --class quick` for a
10-minute quick check of any name. Checks named `quick`, `quick-check`, `check-quick`,
`lint`, or `format` default to 10 minutes. Set an individual timeout with
`check-set NAME --command CMD --timeout-ms MS`. New projects discover their delivery
branch from Git, preferring the remote’s recorded default branch and then the tracked branch.
Use `ktask delivery --remote REMOTE --base BRANCH` to resolve an ambiguous destination.

### 2. Project configuration

In the project's Git repository (at least one commit, with `git config user.name` and
`user.email` set):

```sh
cd ~/src/my-project
ktask init --check-command 'make check'   # register; omit the option to detect the check
ktask                                     # TUI: a Add, then r Run
```

`init` applies the global defaults only when it registers the project. On a registered project it
sets the check and any switches you pass, then lists what is still missing. It
detects the check on registration through either `init` or the first `add`. It looks for a Makefile `check` or `test` target, `Cargo.toml`, a `package.json` test
script, `go.mod`, Python tests, or a repository check script. Use `--check-name NAME` to name the
detected check. Override only what differs for this
project:

```sh
ktask check-set lint --command 'make lint' --timeout-ms 600000          # add a check; all must pass
ktask model-default review --provider codex --model gpt-6-sol --effort high   # this project only
ktask profile select Anthropic          # use a profile here (or --none)
ktask delivery --mode pr --remote origin --base main                    # use pull requests for this project
ktask init --agent-network on           # let agents that change the project use the network
ktask init --check-before-task off      # skip the checks on a task's starting commit
ktask profile effective                 # each role's model and which level supplies it
ktask profile inherit --all             # drop this project's model overrides
```

Projects resolve the current oversight defaults when a run starts or resumes. Checks cannot
change while an attempt is running. TUI: Configuration → **m Defaults** (models), **c Checks**, **e Preferences** (run
mode, mouse, agent network, baseline checks) and **g Git delivery**. Put project rules for agents
in `AGENTS.md` or `CLAUDE.md` at the repository root.

### 3. Task configuration

A new task copies the project's default executor. You can set an explicit executor and limits
when adding or editing tasks.

```sh
ktask add --title "Fix pagination" --goal "Show every task" --criterion "Final row is visible" \
    --model execution=codex/gpt-6-sol --effort execution=high \
    --attempt-limit 5 --task-limit 6h --stage-limit 45m
ktask edit 7 --model execution=claude/opus --effort execution=high --if-version 2
ktask edit 7 --clear-model execution              # remove the executor and its effort
ktask edit 7 --apply-project-defaults             # copy the project's current executor
```

`--model execution=PROVIDER/MODEL` sets the executor and `--effort execution=VALUE` sets its effort
(`none` clears effort). Limits are `--attempt-limit N|unlimited` (default 3), `--task-limit off|on|DURATION` and
`--stage-limit off|on|DURATION`. Other per-task options are `--kind ai|human|docs`,
`--category NAME` and `--lens NAME`. An edit adds a new revision; a running or finished task cannot
be edited. TUI: **e** Edit the task, then **Models**.

In JSON from `ktask show` and `ktask current`, each `definition.models.execution` is the
executor pinned by that revision (or `null`). The `review`, `validation` and `remediation`
entries show the project's current defaults (or `null` when unset), including on older revisions.
`ktask import --preview` uses the same model fields for the destination project, with
`null` oversight entries if the project is unregistered.

Set `--check-runs N` on `ktask add` or `ktask edit`, or set **Full-suite check runs** in
the task's **Models** dialog. For a category with project checks enabled, a value above 1
requires that many consecutive fresh passes of all enabled checks after work. Each execution
has its own result and transcript in the attempt evidence. A failed check ends the series.
Pause preserves finished checks in the current series while the tree, review base and check
configuration match. The default of 1 allows normal receipt reuse. Starting-state checks
follow the project policy.

### Which value wins

Project settings resolve from the project's own overrides (`model-default`), its selected
profile, then the global defaults. The revision supplies the executor. Use
`edit --apply-project-defaults` to pin the current executor default on an existing task.

## Use ktask on your project

Set up the project with `ktask init` as described in [Configure ktask](#configure-ktask).
Workers run focused tests; the supervisor's full check run is the gate that reviewers read.

Checks can use exit status alone or publish project-owned suite results, diagnostics, counts,
and evidence using [the reporting contract](docs/REPORTING.md). Require structured results with
`check-set NAME --command CMD --report required` or the corresponding **Configuration → Checks** setting.
`--agent-network on` is enabled by default for writable agent turns. `init` exits 4 and lists each fix when the project
still cannot run tasks and prints "Project-specific setup still to do": the verification
command, the delivery destination (when the inherited mode pushes) and domain instructions.
In the TUI, **u Readiness** lists what is missing, with **c Checks** (the first check is
prefilled with the detected command) and **d Defaults** (choose "New projects: Start with
these" to save them globally). Each project keeps its own queue, checks and model defaults in
the same instance database, and has its own supervisor: several projects run at the same time,
each with its own TUI or CLI, and pausing one leaves the others running.

## Move a project to another computer

A project moves as two files: its tasks (`export`) and its settings (`settings-export`). Code
travels with Git. History, attempts, evidence, usage and cost stay on the old computer.

On the old computer, in the project folder, write both files **outside** the repository (an
untracked file stops the next run):

```sh
ktask settings-export ../app-settings.json
ktask export ../app-tasks.tsv            # --scope all also exports finished definitions
```

On the new computer:

1. **Clone** the repository, in any folder, and copy the two files over:
   `git clone URL ~/code/app && cd ~/code/app`. Set the Git commit identity there.
2. **Import settings.** Preview first, then apply:

   ```sh
   ktask settings-import ../app-settings.json --preview
   ktask settings-import ../app-settings.json
   ```

   Import registers the folder as a project when it is not one yet. The preview shows every
   setting that would be added, changed or left as it is, the folder, the paths rewritten to
   it, absolute paths outside the project for you to confirm, and the programs and provider
   CLIs that are missing here. Install and sign in to those.
3. **Import tasks**, then run: `ktask import ../app-tasks.tsv && ktask run`. Import settings
   first: tasks name the custom categories and lenses the settings bring.

What the settings file carries:

- **The project:** checks (in order, including disabled ones), role models, the selected
  profile, project categories and lenses, default lenses, delivery, retention and storage
  limits, agent network, baseline checks and preferences (mouse and planner approval).
- **Shared by every project of the instance** (import marks these `shared`): user defaults and
  user models, all profiles, user categories and lenses. Importing
  them on a computer with other projects changes what those inherit; check the preview.
- **Not carried:** tasks and their history, the project name (the new folder's name, or
  `--project-name`), installed prerequisites, credentials, Git remotes and local cache maintenance opt-ins.

It is one readable, versioned JSON file. Paths inside the project are written as
`${KTASK_PROJECT_ROOT}` and resolved against the importing folder; the recorded source folder
is informational and never used. `settings-export` refuses to replace a file without
`--overwrite` and only reads, so it works while the runner is running. `settings-import`
applies everything or nothing; it refuses a malformed file, a file of a newer format and a
folder that is not the root of a Git repository. It replaces the settings the file names and
keeps all others: it never deletes tasks, history or settings absent from the file, existing
tasks keep their revisions, and importing the same file twice changes nothing. When it would
change what a running attempt uses (checks, delivery, agent network, baseline checks, run
mode, planner approval or retention), pause the runner first (`ktask pause`);
changed checks or delivery also need the attempt to be over, as with `check-set` and `delivery`.

In the TUI, Configuration → **E Export settings** and **o Import settings** (keyboard or mouse)
do the same; Import shows the preview before **Apply**. In `--demo` they use in-memory files
(`/demo/settings.json`).

## Resource limits

A limit exists to stop a runaway producer from filling the host, and only that stops work.
Scratch and output breaches stop the worker at once and are diagnosed. Everything after a worker
or check exits is housekeeping: evidence beyond the artifact limits is listed file by file with
size and checksum, the task continues with the evidence marked truncated, and reviewers are told.
Limits are settings you can see and change, per instance and per project, and they apply to the
next step of a paused attempt:

```sh
ktask limits                                         # values, ceilings, sources, high-water marks
ktask limits artifact_attempt_files --value 8000     # this project
ktask limits scratch_bytes --value 8589934592 --instance
ktask run --raise                                    # raise the limit current paused on, resume
```

In the TUI: Configuration → **R Limits**; on Current a paused task offers
**+ Raise and resume**. Evidence that grows steadily extends its project's limit by itself within
the ceiling, and a plain Resume that would only repeat a pause is refused. A pause on the shared
storage budget (`retention`) offers the same Raise and resume. Details:
[docs/RESOURCE_LIMITS.md](docs/RESOURCE_LIMITS.md).

## Task kinds

A task is one of three kinds. **AI** (default) is code work: the project checks run on the clean
starting commit, after every implementation or fix, and gate review and validation. **Human**
work is done by the owner and confirmed with Mark done. **Docs** is for documents, plans and
other non-code files: it runs like an AI task (implement, independent review, the final judge,
fix rounds, commit and delivery) but never runs project checks. There is
no green-baseline check, no check step, and the worker is told not to run tests or builds.
Review and validation judge the written result against the goal and criteria (accuracy,
completeness, consistency with the code and existing docs, clarity) instead of the Clean Code
bar; a checked-in change must still leave links, references and tables of contents consistent.
Choose the kind in the task form (Kind: AI, Human, Docs) or with `--kind ai|human|docs` on
`add` and `edit`. `list` and `show` print it, `list --kind docs` and the Queue/History filter
(**f**) select it, other kinds are tagged in rows (`[Docs]`, `[Human]`), and TSV export/import
keeps it. A queue of only Docs tasks does not need a configured project check. The kind says who
does the work; for AI-run work the [work category](#work-categories) says how: AI defaults to
**code**, Docs to **documents**, and `--category art` (or any category of your own) changes the
templates and whether checks apply.

## Work categories

A work category tells the AI turns how to do one kind of work. It is a name, a choice whether
the project's checks apply, and one template each to **execute**, **review**, **validate** and
**remediate** (the remediator and the repair turns). ktask fills the task's title, goal,
numbered criteria and the turn's runtime context into the template. Provider profiles stay
separate: a profile says which model runs a role, a category says what that role is asked to do.

Built in: **code** (project checks apply, review holds the Clean Code bar), **documents**
(no checks; judged for accuracy, completeness, consistency and clarity) and **art** (no
checks; judged on the delivered files and the visual evidence available, with no code checks
required). The art templates describe asset work with the tools and files that exist in the
environment; ktask supplies no image-generation tool and no template pretends it does. A task
with no chosen category follows its kind: AI runs **code**, Docs runs **documents**, and Human
work, which the owner does, has none. Existing tasks keep exactly that behavior.

Placeholders, written `{{name}}` (see `ktask category placeholders`): `{{title}}`, `{{goal}}`,
`{{criteria}}` (numbered from 1), `{{category}}` and `{{context}}`. Context is **runtime-only**:
review scope, check results, evidence paths, earlier findings and repair plans exist
only while a turn runs, and a preview shows a labelled stand-in. Values are inserted as typed
and never scanned again, so a goal that mentions `{{context}}` reaches the model literally. A
placeholder only chooses where content goes: a task field or the context that a template leaves
out is appended after it. Write `\{{` for a literal `{{`. Unknown or unclosed placeholders
are reported when the category is saved.

Supervisor rules are not part of a category. Around every template ktask adds its own fixed
rules: read-only sandboxes for review and validation, evidence handling, no commits or branch changes,
scratch only under `TMPDIR`, no questions about permissions, the follow-up callback, and the
structured response with one evidence entry per criterion. Whether checks apply decides the
check steps and which supervisor text a worker or judge receives, whatever the templates say.

```sh
ktask category list                                      # code, documents, art and your own
ktask category save "Poster art" --scope user --no-checks \
    --description "Print posters and banners" \
    --execution 'Design the poster described below as a vector file. Use only tools that exist here; do not claim to have generated an image you cannot show. Task: {{title}}. Goal: {{goal}}. Criteria: {{criteria}}' \
    --review    'Open the exported poster and judge it against {{criteria}}: layout, legibility, palette, dimensions. Context: {{context}}' \
    --validation 'Validate {{criteria}} from the delivered files and any rendered images in the evidence; fail what you cannot see.' \
    --remediation 'Fix each reported poster defect at its cause without changing approved assets.'
ktask category save "Poster art" --scope project --review @review.txt   # this project's own override
ktask category preview "Poster art" --role review        # the effective prompt, runtime parts labelled
ktask add --title "Spring poster" --goal "A3 poster for the spring fair" \
    --criterion "poster.svg exists at A3" --category "Poster art"
ktask category preview --task 7                          # the task's content in its pinned templates
```

A name resolves through this project's override, then the user scope, then the built-in
categories. `category save` creates a category or changes the fields given (`--if-version N`
rejects a stale edit); a new name needs all four templates and `--checks` or `--no-checks`, and
`--from NAME` copies another category first. A template value `@PATH` reads the file.
`category delete --scope user|project` makes the name inherit again. TUI: Configuration →
**w Work categories** lists, creates, edits, overrides per project, previews and deletes them
(a template is one form line: `\n` is a line break); the task form's **Work category** field
selects one, and the Kind default applies while it reads Default.

A task revision pins the category, its checks choice and its templates when it is defined, so
editing or deleting a category never changes a running or resumed attempt; the next revision
(an edit, or one the remediator writes) pins the then-current templates. An attempted task keeps its
category: naming a different one is refused, so switch by copying the task to a new one.

## Review lenses

Without lenses every AI-run task gets one independent review, held to its category's bar. A
**review lens** is a specialist review that a task can use instead. A new project starts with
the **architecture** lens as its default; `ktask lens defaults --clear` returns it to the
ordinary review. ktask ships **concurrency**, **security**, **simplicity**, **architecture**,
**clean-code**, **libraries** and **test-quality**. You can write your own. Selected lenses
share the same task, attempt and ten-round repair budget.

A task with lenses is reviewed once per lens, in the order selected. Each lens gets its own
read-only session on the configured review model, with the task's title, goal and criteria and
the same review scope and evidence (the diff and the check results), and nothing from the other
lenses. The supervisor's fixed review rules apply to each lens. The lenses take the place of
the category's general review. Findings keep the lens that raised them. Once **every** selected
lens finishes, ktask sends the findings together to the final judge for a repair decision.
The blockers the final judge keeps make one fix round for that reviewed source state, one of
the attempt's ten however many lenses found something. Lenses add no owner approval step. After a repair the new source state is reviewed by
every lens again. A paused or interrupted attempt resumes without repeating a lens whose review
of the unchanged source state is finished.

The built-in lenses ask only for defects a reviewer can reach: each finding names the file and
line, the concrete trigger (a step-by-step interleaving, an attacker-controlled input, or the
future change that gets harder), the consequence and the smallest proportionate correction;
anything weaker is minor. Two lenses judge the design instead and may require a redesign.
**simplicity** may require removing an unrequested responsibility entirely. **architecture**
asks for the smallest design that meets the criteria: which existing tool, platform feature or
component already owns each behaviour the change adds, what should be deleted, and whether the
change duplicates platform or library behaviour without a concrete reason. Each of its findings
names the wrong decision, what it costs and the replacement approach, and it never asks for
speculative extensibility or style preferences. The final judge turns such a proven finding
into one redirect plan for the worker rather than a list of blockers.

```sh
ktask lens list                                       # built-in lenses and your own
ktask lens save "Data races" --scope user --description "Shared state in the scheduler" \
    --instructions 'Review only unsynchronized shared state in the change. Task: {{title}} ... {{context}}'
ktask lens save security --scope project --instructions @security.txt   # this project's override
ktask lens preview security --task 7                  # the effective prompt with the task's content
ktask lens defaults --set security simplicity         # new tasks select these, in this order
ktask lens defaults --clear                           # back to the ordinary single review
ktask add --title "Lock the cache" --goal "..." --criterion "..." --lens concurrency --lens security
ktask edit 7 --no-lenses                              # this task keeps the ordinary review
ktask show 7                                          # steps and attempts[].lens_reviews name each lens
```

Instructions use the category placeholders (`ktask category placeholders`); a placeholder only
chooses where content goes and anything left out is appended. A name resolves through the
project's override, then the user scope, then the built-ins. `lens save` takes `--if-version N`
and `lens defaults` `--if-current a,b` to reject a stale edit. A task revision pins the selected
lenses with the instructions they had, so editing a lens or the defaults never changes a running
or resumed attempt. Without `--lens` or `--no-lenses`, a new task takes the project defaults
and an edited task keeps its own. Up to five lenses per task.

TUI: Configuration → **L Review lenses** lists, creates, edits, overrides per project, previews
and deletes lenses and sets the project defaults; the task form's **Review lens 1…n** fields
choose the ordered selection (the first reads Project default, None or a lens; the others add
lenses). Task details list **Review lenses**, and each attempt's report and Reviews view
label every lens verdict and its findings.

## Ops: short summaries and plain requests

The `ops` model makes the routine calls that need no strong model. It writes one sentence for
each failure or fault (`!` in the TUI or `--raw` shows the stored text), reads a
routine case before the remediator does, and carries out a plain request:

```sh
ktask ops "stop the current task, I want to rewrite it"
```

It can only stop, resume or retry, as far as the task's state allows. It never edits
files, runs project commands, judges findings or changes a task. If its CLI is not installed,
ktask works as without it.

## Task discussion

Press **d** or click **Discussion** to open the task's full-screen conversation. The newest
topic opens first. Click another topic or press **Alt-Up/Down** to switch. A dot marks topics
with unread messages. Each topic shows when it opened and when someone last posted. Each
message names its author and role. Type below the conversation and press **Ctrl-S** or click
**Send**. Use **Ctrl-N** for a new topic and **Ctrl-B** for the full brief sent to agents.

From the CLI, use `ktask discussion ID` to read all topics, `topic TITLE BODY` to start one,
or `reply TOPIC BODY` to reply. The worker reads the discussion at the
start of each of its turns. Messages do not change the task or the workflow.

## Run real work

Use an ordinary Git baseline commit in the registered checkout. Before starting a fresh task,
ktask saves unrelated staged, unstaged and untracked edits in a named owner stash. It restores
the files and staging after execution when the paths are safe to apply. Overlapping changes
remain recoverable in the stash. Successful work is committed locally by ktask. Failed or
paused work stays in place for the same task. Inserting remediation tasks checkpoints that
unfinished work under the workspace lease before switching tasks. The commit is labelled
unfinished and leaves the failed attempt recorded. Project checks are trusted shell commands.

For self-hosting, explicitly install `ktask` with `make install` (`scripts/install-user.sh [--root DIR]`),
then use that installed executable to supervise this source tree. The script installs outside build
outputs, refuses to overwrite a supervisor that is currently running, and verifies the installed
instance and path. `make self-host` (`scripts/self-host.sh`) then registers this checkout with the
installed `ktask`, sets the `make check` project check, and sets model defaults for every role;
environment variables documented in the script override the models, efforts, and check timeout.
Rerunning it only updates those values. `cargo build` only replaces development build products, not the
installed supervisor. Tests and `ktask-dev` use separate databases; execution in the **same** Git
repository is mutually exclusive across instances. Use private checkouts for concurrent test runs.

Open **Configuration → Defaults** to set models, **Checks** to add an enabled check,
and **Preferences** to set mouse support and planner approval. Check edits are blocked
during running, paused, or waiting attempts. Cancel and invalid edits leave saved values unchanged;
stale forms must be reopened. Defaults and checks use relational SQLite rows; preferences use
a typed, atomically replaced file under the instance config directory.

Defaults apply to new tasks only; see [Configure ktask](#configure-ktask) for existing tasks.
In Current, **Run** starts a detached supervisor that continues in queue order after verified
success. Press **B** or click **Stop after** on Current or on a selected Queue task to stop the
run when that task completes. Use the same control to clear its marker. You can edit the marker
while work is running. It follows the task when moved and survives pauses, retries, waits and
restarts. Completion consumes it, including **Mark done**. Cancelling or superseding a task
discards its marker. New tasks and copies start without a marker. Another Run can continue
with the next task.
Replying to a question makes that task ready again. Approving current or marking Human work done
continues an active queue unless a stop took effect. A saved intervention stays saved if starting
fails. The footer explains the blocker.
**Pause** stops/reaps workers before recording paused state; **Run/resume** retains the attempt
and compatible session. Closing the TUI does not stop the supervisor (the background runner):
press `p` on any screen, or run `ktask pause`; it returns once the runner has exited. Start it again with `r` or `ktask run`.
From any directory, `ktask pause --all` pauses active runners in both `ktask` and `ktask-dev`.
Before an upgrade, `ktask shutdown` also closes open TUIs.

A failing check returns to the worker directly, and so does every blocker the final judge
keeps. For a failed Verify, Review, or Validate step, Current shows up to four wrapped lines
summarizing what failed, what the worker is fixing, and why. Current labels the worker's
statement about what changed as unverified until the next result. Path and History details
keep the explanation for each repair round. Each fix round regenerates proof. The ten-round
limit applies, then the remediator takes over. A terminal failed attempt opens a separately
recorded repair attempt.
Two optional time limits, both off by default (Models, or `--task-limit` / `--stage-limit` with
`off`, `on` or a duration such as `45m`): the **task limit** (6 h when on) caps active time across
all attempts; the **stage limit** (30 min when on) caps one agent turn and restarts with every
result, so an agent cannot run long without returning anything. Inserted repairs inherit the
failed task's limits. Insertion does not
reset the original coding budget; Models/limits can grant additional attempts while keeping all
failure evidence. Startup failures show the runner's error directly in the TUI and CLI.
A failed attempt is repaired automatically: the next attempt opens with the remediator, and
the queue keeps going. Automatic recovery stops when its limits are reached:
the attempt budget or the task's time limit is used up, the remediator used its three turns
without settling the task or replanned ten times, or the provider/environment failed three
attempts in a row
(five failures of any kind when the budget is unlimited). Then Current shows a red
**EXECUTION STOPPED** banner with the reason, why it was not resolved automatically, and what to
do next. An unresolved failure never advances the queue. Human work and approval stop
automatic work; a question does not.

Use `ktask stop-after ID` to mark any unfinished task and `ktask stop-after ID --clear`
to remove the marker. `current`, `show` and `list` expose it as `stop_after_completion` in JSON.
`run`, `resume` and `retry` continue in queue order from the current task. Completing a
marked task consumes its marker and ends the run before another task starts. `--background`
detaches the supervisor.

`pause` stops the runner and waits for it;
`discussion ID reply TOPIC TEXT` answers a question. `stop ID` returns a live task to
Pending and prints the stash holding its changes; `done ID --reason TEXT` marks any unfinished task
done. `cancel ID`, `supersede ID --by 3,4` and `copy ID [--before ID]` manage pending and finished
work. A supervisor that died leaves its attempt to be settled as paused by the next `run` or TUI
refresh; worker processes it left are stopped first.
Execution, review, validation and repair-worker connection failures retry twice within the same attempt, with short
interruptible backoff and preserved work/session; a failed attempt is then repaired
automatically as above. Infrastructure failures do not spend the coding budget. Rate and usage limits never fail a task:
the attempt/session waits until the provider's own reset time when it names one ("try again at
Oct 26th, 2026 11:32 PM", "try again in 20s"), else backs off 1, 2, 4, then every 8 minutes.
Current Task shows "Provider limit until <time>". The run resumes automatically when the wait
ends unless the owner has paused it. Provider errors before the next successful turn count as
the same outage.
An expired or rejected login is not a limit: ktask asks the owner once to sign in again (for
example `codex login`), as a project setup question, and the queue waits for the reply.
Pause stops automatic waiting. Resume (`r`, or `ktask resume`) never waits: it asks the provider
again at once, for example after buying credits; a limit that still holds records a fresh wait.

Every provider gets explicit per-role models, schema-checked structured results, session reuse,
uncached input tokens with disjoint cache counts, and the same failure semantics: limits wait,
infrastructure failures retry and never spend the coding budget. Execution and the remediator
write. Review, validation and diagnoses inspect evidence in read-only turns. For dependency
remediation, the supervisor runs the chosen installation and verification in a project-scoped sandbox. Authentication always uses the
provider's existing home (`~/.codex`, `~/.claude`, `~/.local/share/opencode`).
- Codex: `codex exec --json`, sandbox `workspace-write` or `read-only`, `--output-schema`; user
  configuration/rules are not inherited and no approval/sandbox bypass flags are used.
- Claude Code: `claude -p --output-format stream-json --json-schema`; MCP servers and user settings
  are not loaded. Workers use `bypassPermissions` (Claude Code has no workspace sandbox, so they can
  write outside the project like any shell); readers use `dontAsk` with only Read/Grep/Glob and
  read-only `git`/`ls`/`cat`/`rg` commands. Usage limits wait for the reported reset time.
- OpenCode: `opencode run --format json --pure`; the schema travels in the prompt because
  OpenCode has no schema flag. Workers pass `--auto`; readers get an `OPENCODE_PERMISSION` policy
  that denies edits and all but read-only commands, and `run` rejects anything else. Per-step
  usage and cost are summed; `retry-after` sets the limit wait.

Provider cost is recorded when reported (Claude Code and OpenCode), otherwise unknown. The guardian supplies owned `TMPDIR`, kills/reaps descendants, and cleans scratch
before another worker starts. Repository files and provider session history are not scratch.
Codex execution excludes general `/tmp` writes while allowing the owned `TMPDIR`.
Supervisor check transcripts are durable artifacts under the instance state directory, with
relational artifact records. Read-only reviewers receive their paths and inspect actual output,
not just an executor's summary. Include `--show-output` or `--nocapture` in custom checks whose
passing output reviewers need. Terminal screens are verified separately, against the
[golden screen set](#golden-screens).

Reviewers start with an evidence packet, not raw log tails. Its inline result preview is at
most 12 KiB regardless of archive size. Read-only JSONL indexes list every criterion,
latest check, prior step and artifact, with source-tree identity, checksums and missing/pruned
status. Full reports and workflow context remain accessible separately. Review and validation
must inspect each criterion's cited proof, unresolved critical findings and required images or
screens; old assessments and executor claims do not establish a pass.

`ktask evidence FILE --offset 0 --limit 4096` reads a bounded page without opening the database.
Add `--search TEXT` for literal search. Follow `next_offset` until `eof`; each search scans at
most 1 MiB. The maximum page is 8192 bytes. Use the image viewer for image evidence.

### Golden screens

Terminal screens are text, not images. The PTY tests record each screen of the real binary
through one helper (`support::record`), and `tests/golden` holds the approved set: one
`.screens` file per test with its frames in order, each under `@@ step · COLSxROWS · input`.
A frame that is identical for keyboard and mouse is stored once as `keyboard+mouse`.
Only a settled frame can be recorded: after the store the TUI shows changes (apart from a
running worker's active-time heartbeat), a wait returns a screen only once two refresh
intervals have passed without a further change to the store or to the words on the screen.
Tests can wait for an explicit intermediate transition without that store-settling step.
Only waits that settle a frame can supply it to `support::record`.
A frame of a terminal that has received mouse input is refused with a keyboard label.

Before comparison the helper normalises only volatile tokens, by the named rules documented in
`tests/support/normalise.rs`: temporary paths, scratch names, the checkout path, the version,
dates and clock times, elapsed and waiting durations, the demo simulator's timed progress, the
host's disk space, what a storage-budget pause measured, what the storage preview found
allocated, and generated hashes and operation IDs. Configured values stay as shown, and no line, frame or test is masked. A rule cannot make a screen that was taken too early stable:
wait for the state the screen has when the work behind it has settled, then record it.

`make check` records the screens afresh and fails, with the differing lines, on a screen that
differs from its golden, a screen without a golden, and a golden that no test produced. It never
rewrites golden files. A test marked `#[ignore]` records nothing: the gate reads from the run's
Nextest events that it was ignored, keeps its approved screens without verifying them, and fails
if its golden file differs from the approved one; `make golden` leaves that file as it is. After
an intended change, regenerate the set and keep the result in the same change:

```sh
make golden
```

The golden files in a change become approved when its task passes review and validation and is
committed. The check compares the recorded screens with the set committed at the task's starting
commit (`KTASK_BASE_COMMIT`, which ktask passes to every check; `HEAD` otherwise) and archives
one `changed-screens.txt` report: the before and after text of every new, changed or removed
screen, and how many matched. The `golden-screens` suite declares this artifact and the
project's review instructions in the [version 1 check report](docs/REPORTING.md#evidence-for-review).
Review and validation inspect the new and changed frames and check the reason for any
removal. The suite explicitly declares `none` on a complete comparison with zero changes,
which archives no screen file. Missing or incomplete declared evidence blocks acceptance.
Attempt details and CLI `show` name the report; `artifact ID` prints it, and review turns page
it with `ktask evidence`.

Screens are compared as laid out. Test sandboxes are named after their test and padded to one
path length, so `TMPDIR` must be at most 41 characters long (a ktask worker's scratch directory
and `/tmp` both are).

ktask reads suite results only from project-emitted `KTASK_CHECK_RESULT` records. Projects own
the adapters that translate native tool output into version 1 records. Optional reporting also
supports unversioned records and exit-code-only checks. See [Check reporting](docs/REPORTING.md)
for examples and migration guidance. Full transcripts remain archived under the finite safeguards
in [resource limits](docs/RESOURCE_LIMITS.md).

`make check` uses Cargo Nextest. Its libtest JSON events include an `exec_time` in seconds
for each completed test in the check transcript. The supervised report also lists the ten
slowest. Nextest uses one test slot per available CPU. The gate sets no duration threshold.

Opt-in live verification (incurs model usage; disposable project and app state):
```sh
KTASK_LIVE_MODEL=gpt-6-sol KTASK_LIVE_JUDGE_MODEL=gpt-6-astra \
  cargo test --locked --test tui runner::live_codex -- --ignored --nocapture
```

This runs two consecutive tasks in a second disposable project with the real provider,
checks their commits and distinct model roles, verifies the first project's queue is untouched,
and inspects the completed queue through mouse and keyboard terminal interactions.

## Task CLI

The terminal shows its startup step while it opens the database and loads the workspace.
Press `q` to quit while it loads. Launch timings are in `tui-startup.log` in the instance's
state directory shown by `ktask --paths`.

Without a command, the app opens the TUI. Task commands run without a terminal; `--help` and `<command> --help`
describe all flags. Use `ktask` after explicitly installing production, or the development binary:

```sh
cargo run --locked -- add --title "Fix pagination" --goal "Show every task" --criterion "Final row is visible" --approval draft
cargo run --locked -- list --json
cargo run --locked -- show 1 --json
cargo run --locked -- approve 1 --if-version 1
```

- Read: `list`, `show ID`, `current`, `events`, `stats [--all]`, `report list|show [ID]`. List scopes: queue/history/all;
  filtering never sorts execution order. `current` returns null on an empty registered queue.
  `ktask list`, `ktask show ID` and `ktask current` include the Boolean `remediated` on each task
  they return in JSON. Text output from `ktask show ID` prints `Remediated: yes` or `Remediated: no`.
- Storage: `storage` previews logical output and artifact bytes; `storage --apply` removes
  eligible content. `retention DAYS [--if-version N]` sets the age policy (default 30 days;
  0 allows immediate cleanup of closed work). Both commands support `--json`.
- Build caches: `cache` shows the maintenance command and timeout for the selected project.
  Use `cache set --command COMMAND` to enable maintenance, `cache set --timeout-ms MS` to
  change its time limit, and `cache disable` to turn maintenance off. Set and disable
  support `--if-version N`. All support `--json`.
- Kinds: `add`/`edit --kind ai|human|docs`; `list --kind docs` filters; text `list` prints
  `ID, version, state, kind, title`, and JSON carries `"kind"` and `"category"`.
- Categories: `category list|show|save|delete|preview|placeholders`, and `add`/`edit --category NAME`
  (see Work categories); `edit --kind` alone returns to that kind's default category.
- Review lenses: `lens list|show|save|delete|defaults|preview`, and `add`/`edit --lens NAME` (repeat,
  in review order) or `--no-lenses` (see Review lenses); JSON carries `"lenses"` and, per attempt,
  `"lens_reviews"` with each lens's summary and findings.
- Change: `add`, `edit ID`, `move ID --before ID`, `approve`, `reject --reason`, `stop`, `done`,
  `cancel`, `supersede --by`, `copy [--before ID]`. Each task's JSON lists its `state` and the
  `actions` it offers; a refused action exits 4 naming both.
- Models/limits: add/edit accept repeated `--model ROLE=PROVIDER/MODEL`, `--effort ROLE=VALUE`
  (`none` clears effort), `--clear-model ROLE`, `--attempt-limit N`, `--timeout-ms N` (`unlimited`
  removes either limit), `--task-limit off|on|6h`, `--stage-limit off|on|30m`. Edit preserves omitted fields; `--criterion` replaces the entire list.
  `--pending` edits the newest draft; `--approval ready|draft` controls the new revision.
- Files: `import tasks.tsv --preview` validates without touching storage. Import commits a batch;
  `--before ID` controls placement. `export tasks.tsv --scope all` refuses replacement unless
  `--overwrite` is explicit. Definitions only, not history backups.
- Settings: `settings-export FILE [--overwrite]` and `settings-import FILE [--preview]` move
  everything configured that is not a task (see Move a project to another computer). JSON
  export lists `written`; import and preview report `changes`, `rewritten`, `outside` and
  `missing`.
- Selection: `--project DIR` selects a canonical project root without changing instance identity.
  Read commands do not register projects or create absent databases; missing projects return 3.
  Add, import, settings-import (or the TUI) register a project. `--project-name NAME` resolves a
  new-root name collision.
- Concurrency: agents should pass `--if-version N` from list/show for every existing-task mutation.
  Without it, the command reads the latest version and still guards its transaction. A conflict
  never silently retries. Successful mutations return committed ID/version receipts; reread for state.
- Attribution: defaults to `human: owner`. AI callers must pass `--actor-kind ai --actor NAME`;
  this is audit metadata, not authentication. Explicit AI actors cannot mark Human work done.
- JSON: `--json` emits one `{"schema_version":1,"ok":true,"data":...}` object on stdout;
  errors emit `{"schema_version":1,"ok":false,"error":{"code":"...","message":"..."}}`
  on stderr with empty stdout. Help/version remain plain text. JSON file/path output requires UTF-8.
  Exit codes: 0 success, 1 I/O/database failure, 2 usage, 3 missing task/project, 4 state/version conflict.
- Events use ascending IDs, `--after ID`, and `--limit N` (1–1000); JSON returns `next_after`.
  Show includes all revisions/attempts and the latest 2000 stored output records per attempt.
  Missing cost is null, not zero. Check state before retrying after a lost mutation response.

`--paths --json` reports the absolute executable and isolated data roots. Future agent callbacks
must use the supervisor's absolute executable, never a bare name resolved through `PATH`.
