# Working agreement

- High-level tasks are the default. The worker owns investigation, design,
  implementation and verification within the task; independent agents review and remediate.
  Keep planning brief. Separate specifications and breakdown are optional, never prerequisites
  merely because implementation details are unspecified. Preserve the full goal and acceptance bar.

- ktask is measured by delivered results: cost to result first, then time to result.
  Run project checks on the clean starting commit first. A red start is not a hard stop and
  not the task's fault: the worker disables a flaky test, and anything else goes to the
  remediator with the failing evidence.
- The normal lifecycle is implement → check → review → final judge → fix within one attempt.
  The worker applies each fix in its resumed implementation session.
  A failing check goes straight back to the worker with its failing tests and errors, for as
  long as the task has rounds. A flaky test is disabled by the worker (below). A worker reports
  a failure it can neither fix in scope nor disable as flaky, such as a deterministic failure in
  code the task did not touch, instead of editing unrelated code; the remediator then takes over
  at once. A red start gets one worker turn that only disables flaky tests; the remediator
  settles anything else. Neither spends a round.
- A flaky test never sends a task to the remediator. A test is flaky when the task did not add or
  change it and it is shown to fail intermittently: it passed on the same or an equivalent tree,
  or its failure is timing or ordering. Whoever meets it with write access (worker or
  remediator) disables that test and nothing else, never product code, golden files or other
  tests, with `#[ignore = "Flaky: <how it fails>; see #N"]`, files one follow-up draft and
  carries on. The draft is titled `[finding #T] <test> fails intermittently and is disabled`;
  its description says where the test is, how it failed with the evidence, and the options: make
  it stable, or delete it if what it covers is proven elsewhere. When an open task already
  covers the test, nothing is filed and the reason names that task. A test the task added or
  changed that fails intermittently is a blocker to fix, never to disable. Reviewers and the
  final judge check every disable: the test is untouched by the task, the follow-up exists and
  nothing else is ignored.
- Reviewers advise; the final judge (the validation turn) decides. It validates the criteria and
  gives every finding one verdict. It drops a finding that is not real, not proven, a matter
  of taste, or hardening and edge cases beyond the criteria, with a one-line reason; a dropped
  finding never blocks, never costs a round and is never filed, and later reviewers and judges
  of the task see it, so one raised again without new evidence is dropped again. A finding
  blocks only when a required check fails, a mandatory criterion is concretely unmet, the task
  caused a regression, changed code can lose or corrupt user data or break security, a test is
  disabled against the flaky-test rule, or an
  architecture or simplicity lens finding verified in changed code names a wrong design decision
  (answered by one redirect plan, never a list); a
  blocker states the requirement, trigger, evidence and required outcome, and a reviewer's
  suggested fix is optional: the worker may meet the outcome by any smaller change, including
  deleting the code. A real finding outside the task's scope (pre-existing, untouched code) is
  deferred; each minor finding of the accepting verdict is filed as its own draft. When
  nothing blocks, the task is accepted without another review cycle. Only an in-scope
  blocker costs a round. Never let a review pull a task beyond its goal. For a failed Verify, Review or Validate, Current shows up to four wrapped lines
  naming what failed and what the worker is fixing and why. The worker supplies the Verify
  summary in its repair turn. The reviewer and final judge write theirs with their verdicts.
  Name each blocker and give their total when there are several. If the summary is missing,
  name the step and check and point to the log. Label the worker's change statement as
  unverified until the next result. Keep each repair summary in Path, History and ktask current.
- Every final-judge verdict, from round 1 on, ends with a direction call and its evidence: is the
  work getting closer to done, and is this the right direction? Improving means fewer or smaller
  blockers, more criteria met and a change not growing without reason. Not improving means the same
  behaviour blocked again, new blockers created by the last repair, the change growing after the
  first passing check, or an approach that duplicates a tool or component that owns the behaviour.
  Not improving, or a wrong approach, is a redirect with a plan: what to drop, the different
  approach, which existing component owns the behaviour and how to prove it. The worker's next
  round follows the plan and may delete or replace its earlier code; reviewers judge the new
  approach against the criteria. A redirect is an ordinary repair round and never marks the task
  remediated. When the only better direction would change an explicit requirement, the judge asks
  the owner one question with the smaller alternative and its cost, as every question is asked
  (below). Calls are stored per round, carry across attempts, restarts and replans, and
  show in Current's Workflow rail and Activity. REPAIR says to follow a redirect plan instead of
  repairing in place.
- Nothing waits on the owner. An agent asks only what the code, History, knowledge, docs and the
  discussion cannot settle; otherwise it decides and records the decision. Every such question
  (worker, final judge, remediator, prerequisite or planner) is one message in the task's
  discussion stating the concern and one question. The attempt ends with its work stashed as Stop
  does, the task returns to draft, and the queue goes on with the next task. The owner's reply is
  the only action needed: the planner revises the task from it and makes it ready, AI-attributed
  and citing the reply, with no approval or acknowledgement. The header glyph and Current show
  the one sentence. Add no other channel, dialog, field or wait for owner input.
- The planner checks every task against earlier decisions (History criteria and commits,
  AGENTS.md, docs/USECASES.md, knowledge, the discussion) when it is added, edited, broken down
  or revised, and before its baseline if not yet checked (`application::reversal`). It settles a
  reversal itself: an intended change of direction gains a criterion to carry it through
  everything that states the old behaviour, a mistake is revised away, and only what cannot be
  told is asked, once, as every question is. A task that reverses nothing gets no note. Each
  verdict is recorded on the revision with its evidence. Add no acknowledgement or gate. Queue
  review does the same for commits to AGENTS.md or docs/USECASES.md made outside ktask and
  files a draft to reconcile each.
- A filed finding becomes a draft at the end of the queue, where the planner reviews it like
  every added task, and always one task for one problem: never a list. Its title is `[finding #N]`
  (the task it was found in) and the problem in one actionable line; its description says
  where the problem is, the impact of leaving it, and the options to fix it, in plain short
  sentences. A finding that cannot be stated in one such line is not filed. The final judge
  sees the queue and never files what an open task already covers;
  the same finding is filed once. Keep the queue free of duplicate, overlapping or conflicting
  tasks.
- The planner is the queue's gatekeeper. It reviews every task that anyone adds or edits, and
  the whole queue when the owner asks; preparing a draft and reviewing it are one step. Every
  review applies the same written criteria, kept in one prompt template (sound, in scope, one
  problem, not a duplicate or overlap of an open task, consistent with recorded decisions), and
  records one outcome per task: approve a sound draft, keep it as it is, revise it, or return a
  ready task that has not started to draft. A merge or proposed rejection is advice on a draft,
  decided by the owner. It returns a task only with a question no agent can settle, posted in
  the task's discussion; otherwise it revises or approves it itself. Approve and Return to draft
  go through the lifecycle state machine, are AI-attributed with a one-line reason, and are
  never shown as the owner's. Where a project requires review of planner work, the planner
  approves nothing. Reviews run in the instance observer, read-only on committed source, and
  never hold up a task; a failed one is recorded and tried again by the owner's next Run.
- The remediator takes over whenever the normal loop does not finish: blockers after ten
  rounds, checks that keep failing, or a failed attempt. It has write access and settles the
  task: accept the work when the goal is met, fix it itself (the supervisor reruns the checks),
  send it back to the worker with a plan, revise the task, insert prerequisites, or give the
  owner one clear question or action. Work it accepts or fixes before the final judge ever
  ruled on it is then reviewed and judged; nothing completes unreviewed. It files out-of-scope
  problems as drafts like the final judge, and it handles a flaky test by the same rule as the
  worker. It gets three decided turns per task; then the task
  stops for the owner. Most tasks must finish without it. Persist phase, round and turn counts across
  pause/resume. Preserve historical failed records.
- The ops role makes ktask's routine judgement calls, too fuzzy to script and needing no strong
  model. It is a model role like the others and does exactly four things. It summarizes every
  failure, fault and item that needs the owner in one sentence, with the stored text one key or
  one CLI flag away. It reads a routine case before the remediator or a dependency turn and
  settles it on stated evidence, or passes it on unchanged with its reading. It carries out a
  plain owner request to stop, resume or retry through the lifecycle state machine.
  It keeps each task's brief of its discussion (below).
  One rule says what is routine: the hand-over offers a settlement the supervisor applies by
  itself (a probed prerequisite is met, the one bounded limit raise, one repeat of a step that
  failed outside the work). Ops never edits project files, runs project commands, decides a
  finding or changes a task's goal or criteria. Its decisions and actions are AI-attributed
  with their evidence in Activity. It is never a prerequisite: without an answer the stored
  text shows and the work goes on. Settle through a new settlement of the same rule, never a
  path of its own for one example.
- A test count is a signal, never a verdict: the supervisor reports a drop to the final judge as
  an advisory and forces nothing. Measure quality with standard tools and report formats, not
  custom scripts or counts.

- Normal TUI tasks are now persistent. The owner authorized SQLite wiring through shared
  application commands. Keep deterministic execution/AI fixtures isolated behind `--demo`;
  never execute them against a real project or open its database in demo mode.
- Follow the owner's `docs/USECASES.md`: Current Task opens at startup and shows the
  first unfinished task in execution order, retaining it while running. A task that asked the
  owner keeps its place and is passed over while there is other work. An unresolved failure
  blocks later work; remediation may be inserted before it when it is not running.
  Queue, History, Configuration, and Projects are separate screens. Projects lists
  every project of the instance and opens one at a time; queues, execution order and runners
  stay per project, and no screen merges tasks across projects. Starting the TUI outside a
  registered project never registers one by itself. Deleting a project removes its rows and
  ktask's own files only after its exact name is typed, never anything in its folder; moving
  one changes only its registered folder. Both require its runner to be stopped.
  Only current can run, resume, or retry; Queue contains current/pending work in execution order, without sorting.
- The task state machine (`application::lifecycle`, docs/USECASES.md) is the one source of
  what a task allows; TUI, CLI and runner all ask it. Stop returns any live task to Pending
  with its changes stashed; remediation is automatic only. Do not add side paths around it.
- Support every user flow with both mouse and keyboard. Enable mouse support by default;
  allow disabling it in Configuration. Test both input paths in the real terminal.
- Separate Queue (browse/manage work) and Current Task (execution, output, events).
  The coloured glyph beside the task number in the two-line header is the global run status.
  Preserve each view's selection and scroll independently.
  Validate with 200+ tasks across Queue and History; dialogs perform actions.
- For every view and interaction, drive the real binary in a pseudo-terminal and inspect
  its rendered screen. Unit tests alone do not count. If you cannot inspect or test it, STOP
  and report the blocker; do not mark it done or continue dependent work.
  Read-only review/validation agents inspect the check transcripts and the changed-screens
  report instead of rerunning writable tests. Missing evidence still blocks acceptance.
- Every test is deterministic and fast: its result never depends on timing, host load or how
  processes are scheduled. A test waits only for an event: the UI's answer to a synchronisation
  request (`src/sync.rs`), a process that exits, a lock that is released, or a marker its
  fixture writes. It never sleeps to let something happen, never takes a quiet screen for a
  final one and never asserts a wall-clock duration; time a behaviour depends on is injected or
  stepped. A fixture process that must outlive a step blocks on something the test controls,
  never on a finite sleep. What a test records or asserts is final: nothing still running can
  change it. A test that cannot meet this is replaced by a unit test or a mock that proves the
  same behaviour, or removed when the behaviour is proven elsewhere. A flaky test is handled by
  the flaky-test rule above, never by a rerun, a retry or a wider margin.
- Terminal screens are proven against the golden set in `tests/golden` (README, Golden
  screens). Tests keep a screen only through `support::record`, from the real binary in a PTY,
  at both sizes and by both input paths; they never write evidence files and never render
  images. `make check` fails on a differing, new or no longer produced screen and never rewrites
  golden files. After an intended UI change the worker runs `make golden` and leaves the updated
  files in the task diff; they are approved when the task passes review and validation and is
  committed. Matched screens are proven in code: review and validation judge only the new and
  changed screens in the check's `changed-screens.txt` report. The project's version 1 check
  report declares the artifact or an explicit zero-change result and gives the review
  instructions. Normalise only volatile tokens,
  by a named rule; never mask a frame or a test, and never drop a screen.
- A task's discussion is topics with plain messages and nothing else: Reply and New topic in the
  TUI and `ktask discussion`. A message has no type and requests nothing; each shows its author's
  role (owner, planner, worker, reviewer, judge, remediator, ops, ktask), and an AI is never the
  owner. The worker reads the stored discussion on every turn. Add no delivery state, planner
  requests or message actions.
- After each new message ops rewrites the task's brief: short lines of what the owner wants and
  what is open, citing message numbers. Planner, worker, reviewers, final judge and remediator
  read the latest brief on every turn, and each step records the version it read. A brief that
  changes during a turn resumes that agent's session with it, and a verdict given against an older
  brief is given again before acceptance. A failed brief keeps the previous one with a note and
  the raw messages, and never stops work. What the owner says about how the whole project works,
  ops writes to the knowledge base at once, without a proposal: AI-attributed, naming the source
  message, and revertible.
- The owner authorized persistence, CLI and real orchestration. All use shared application
  commands. Execution must pass supervisor checks plus independent review/validation
  before success. Never present simulated outcomes as real. CLI JSON and exit codes are contracts.
- The owner has authorized the relational SQLite schema and migration layer. This is
  application code, not disposable scaffolding. TUI mutations use `application::Service`;
  SQL, validation, transactions and version guards stay outside the TUI. Never serialize
  the mock/UI model into a database payload. CLI edits may supply `--if-version`; retain the
  same transaction/version guards as the TUI. Actor attribution is explicit metadata, not
  authentication. Never attribute an explicitly AI-issued approval to a human.
- The schema is unreleased V1: edit migrations/0001_relational_state.sql in place. Do not add
  conversion migrations or legacy fields for earlier design drafts. Never reset existing data.
- Task, revision, and attempt have separate lifecycles. Planner/remediator work uses ordinary
  tasks; approval is required only by policy. Select the latest ready revision and show newer
  drafts separately. Store execution state only on attempts; derive the displayed task status.
  Keep the executor model/optional effort and attempt/time limits on each revision; review,
  validation and remediation always use the project's current defaults when they run.
  Rate-limit waits resume the same attempt; infrastructure failures do not consume the coding
  budget.
- Agent network is on by default: for new projects, in the user defaults, and for every agent
  that can change a project (worker and remediator). Never ship an Off default and
  never make the owner switch it on. Off stays an explicit per-project choice.
- Every long-lived ktask process registers an instance session (`instance::Session`), and
  `ktask shutdown` ends them all: TUIs, runners and interactive planning sessions. After it, nothing
  may still run from the installed executable. Files that processes of one instance coordinate
  through live under its state directory, never under a path that depends on the environment
  of whoever started the process.
- The project owns check commands, native-output adapters and setup directions.
  ktask consumes the versioned records in docs/REPORTING.md, retains the raw transcript,
  and presents owner actions and readiness rechecks. It never derives results from native
  framework logs.
- Before a prerequisite can stop execution, the remediator reads its source, reproduction,
  current machine evidence, task discussion and owner answers. It decides whether it is met,
  relaxes or removes unjustified requirements, installs and verifies inside the project, or
  asks the owner for one exact action with the reason and acceptable versions. Only the remediator
  may install, with writes confined to the project and its own tool directories and without
  privileges. Install and verification output goes in Git-ignored locations so it stays out
  of task checkpoints. Host setup belongs to the owner. Dependency turns do not spend the
  remediation budget.
- Reviewers and the final judge are read-only and never run anything: review holds the Clean
  Code bar on the diff, the final judge checks the evidence is complete. The remediator may
  build, test and edit. Carry the original task's round count across replans. Permission and
  sandbox limits are never questions for the owner; missing local prerequisites use the
  dependency request.
- Normalize input_tokens to uncached input for every provider; cache read/write are disjoint.
- Before switching tasks, preserve useful work, stop/reap workers, and clean owned scratch.
  Same-task retries may keep their workspace and reuse a compatible AI session. Never discard
  useful changes to satisfy cleanup or rewrite failed attempts when resolving their task.
- Versioning: the product name is `ktask RS`; the Cargo package version is the release version.
  Every small change increments the patch version and every large change increments the minor
  version, in the same commit; the major version changes only on the owner's direct request.
- Run `make check`. Use compiler/Clippy diagnostics and behavioral tests, not custom
  file/function line limits. Use complexity and duplication measurements to guide review;
  do not invent metric gates or refactor solely to satisfy a number.
- A resource limit exists to stop a runaway producer from filling the host, and only that may
  stop work. Everything after a producer exits (collecting and archiving evidence, bookkeeping)
  is housekeeping: complete it or degrade with a visible note, never pause sound work. Limits
  are stored settings the owner sees and changes (docs/RESOURCE_LIMITS.md); environment
  variables only override them in tests. Never retry an unchanged deterministic breach or
  repeat a recorded result.
- Resource-limit tests use explicit small per-test budgets and fixtures. Never create a
  production-scale capacity fixture inside an enclosing task's `TMPDIR`; its guardian
  accounts for those files too. Assert the specific capacity failure and cleanup.
- Keep prompts, specs, and reports short. State the outcome, constraints, and proof.
- Self-hosting: `ktask` supervises development; `ktask-dev` and tests own separate app roots.
  Never infer the instance from cwd, build profile, filename, or inherited environment.
  Future agent callbacks must use the supervisor's absolute executable path, never bare `ktask`.
- Every task/check subprocess gets an owned scratch directory as `TMPDIR`; stop and
  reap its processes before cleanup. Tests use the managed sandbox helper and private checkouts.
  Reclaim abandoned scratch on startup, never live work. Keep deliberate logs/artifacts in
  state storage, separate from scratch; never preserve an entire scratch tree for diagnostics.
- Keep the installed supervisor outside build outputs when self-hosting. Do not replace it
  during a run. Workers are guarded by a stdin lifeline, a separate workspace lease and Linux
  subreaper cleanup. Recovery must not steal a live worker's workspace. New tasks require a
  clean Git baseline; retries preserve useful changes. Never reset/clean the user's repository.
