# ktask-mk4

An autonomous software factory that you can see into and change. You keep a queue of features; a
Lead and a developer design, build, review and deliver them, and you judge the results.

    cargo install --path .
    ktask-mk4 init ~/Projects/example --deliver local --full "make check"
    ktask-mk4                         # in the project's folder: the screens
    ktask-mk4 --help                  # everything on the command line

You need Linux, Git, bubblewrap, and Claude Code or Codex signed in.

## Linux packages

The Linux packages workflow builds and install-tests the x86-64 RPM for Fedora
44 and 45 and the amd64 DEB on Ubuntu 24.04. It also produces source RPMs for COPR.
Download the matching package from the [Linux packages workflow](https://github.com/IllyaYalovyy/ktask-rs/actions/workflows/packages.yml) artifacts.

```sh
sudo dnf install ./ktask-mk4-*.fc45.x86_64.rpm   # use fc44 on Fedora 44
sudo apt install ./ktask-mk4_*_amd64.deb
ktask-mk4 --version
```

To build from a committed checkout on Fedora, install `git`, `python3`,
`rpm-build`, `gcc`, `rustup` and `pkgconf-pkg-config`, then run:

```sh
scripts/package-rpm.sh --rpm
scripts/package-rpm.sh --srpm
```

COPR can build directly from the SRPM, or use the repository's custom source
method (`.copr/Makefile`, `make_srpm`). Enable networking for the build to fetch
Rust and the locked crates. Packages are written to `target/packages/`.

To build the DEB on Ubuntu 24.04 with Rust and `cargo-deb` installed:

```sh
cargo build --locked --release --package ktask-mk4
mkdir -p target/packages
cargo deb --package ktask-mk4 --no-build --output target/packages/
```

The Claude Code or Codex CLI must be installed and signed in separately. The
optional legacy migration script is included in the package documentation.

## Screenshots

**Current task**

![Current task showing workflow stages, repair history and acceptance criteria](docs/screenshots/current-task.png)

**Task queue**

![Ordered task queue with dependencies and selected task details](docs/screenshots/queue.png)

## How it works

- **Queue and Incoming.** The queue holds approved work only. Follow-ups that the Lead suggests
  wait in Incoming until you approve them or ask for them in Discussion, reject them, or mark
  them done when they have been addressed already (`m`; they go to History and nothing is
  delivered). A task that needs another one waits for it; when you ask for such an item, the
  reply says what it waits for, and so does `status` while nothing else can run. The Lead takes one up by itself only if it repairs a
  fault that one of your tasks left in its own result. Older problems, improvements, rare cases
  that ordinary use does not reach and follow-ups of follow-ups wait for you, so the factory
  cannot keep itself busy. A rare case reaches Incoming only when the Lead recommends doing it
  because it loses or damages data or reports a wrong result as success; it comes besides the
  at most two other follow-ups of a task. Every other rare case is kept with the delivered task
  as a known limit, one line on what leads to it and why it was left, shown with the task's
  result and in its export, and never filed or recorded again.
- **The Lead learns from your decisions.** When you have rejected or approved suggestions, the
  Lead reads them before its next step, with your reasons and what it advised at the time; a
  rejection without a reason counts too. It keeps what they have in common as a few rules
  under Suggestions in its memory, updating a rule rather than adding one per decision, and the
  events say what it will remember. Every follow-up, rare case and environment item is checked
  against those rules before it is filed, so a suggestion of a kind you reject does not come
  back under another title. You can edit or delete the rules like any other memory entry.
  What the Lead rejects itself while looking at Incoming is not counted as your decision. When
  you have decided nothing new, no extra turn is spent.
- **Workflow.** Each task goes through the steps of a YAML file. `end-to-end`, the default:
  the project's full check must pass on the starting code, so that no task is blamed for an
  older failure; this costs nothing when the same files passed before. One developer takes the
  goal and builds the result, and the full check must pass again. Then four fresh reviewers look
  at everything once, at the same time: one at the result, one at the code, one at the
  architecture and one at the tests. Every finding says in plain words what someone does, what
  goes wrong and how that affects them; one that cannot is rejected and never repaired or
  suggested for later. The Lead labels each finding as blocker, follow-up, dismissed or
  duplicate, and only blockers go back to the developer, who decides how to fix them. Later reviews look only at the repair. If project.yaml names a `focused` check, a short
  one, a repair goes back to review after it alone: the full check waits until just before
  delivery, and if it fails there, the developer fixes it first. Without a focused check the full
  one runs before every review. The short check alone never delivers: a project with a focused
  check and no full one holds the finished task until you set `full`, which may be the same
  command, and choose Try again. After three repairs the Lead accepts the work or
  stops. A failing check is fixed without using up a repair. When a check fails because the
  place where it runs is broken, such as a full disk or a service that is down, the developer
  says so instead of repairing: the problem goes into Incoming once, the task waits at that
  check, and Try again runs the check again once it works. When something can be tried only
  with hardware, a service or a machine setup that standard Linux lacks, the work to make it
  testable there goes into Incoming once, and the task neither does that work nor skips a
  check: it goes on, or, when the starting code's check needs it, waits until you approve and
  deliver that item; Try again then checks the delivered item together with what the task did
  so far. What the project installs in its usual way, such as a library or a service its tests
  start, is part of the task. The Lead also helps when the same step fails twice, and tells you
  about the result. `reviewed`: the Lead also designs L and XL tasks first. `solo`: no review. A
  review's list of prompts is its list of reviewers: add your own, remove one, or give one a
  model of its own in config.yaml.
- **A good result** is defined in one place, `prompts/part-task.md`. When you mark a result as not
  what you wanted and say why, the Lead keeps it as an example for later tasks.
- **Working time.** The top of Current says how long the task has been worked on, over all
  attempts. Time counts once when several reviewers work side by side. Waiting for a usage limit,
  pauses, blocked time, replies in Discussion and waiting for the Lead to finish one do not
  count. History and the list of projects show the same total. Versions before 0.10.0 did not
  record waiting, so a total of theirs that may include a wait is marked as approximate
  (`about`, or `~` in a table).
- **The Lead** works for the whole project. Its memory is a file you can edit, and its session
  goes on from task to task. It answers you, and the developer, in Discussion.
- **The operator** is a small model for what needs a look but no engineer. With [Telegram](docs/telegram.md)
  enabled, it answers questions in a shared chat where you can also follow and direct the work
  on several hosts. It has three jobs even without Telegram. When
  a command has done almost nothing for `stuck_after_minutes`, it decides whether the command is
  stuck. If so, only that command is stopped and the agent reads why; when it happens again in the
  same task, the Lead says how to go on. And after each delivered task it looks at what lies
  beside the project's files, once that takes more than `tidy_above_mb`: it removes what nobody
  will use again, such as logs and dumps. Build results stay unless the disk is nearly full or too
  full for a new task to start. It can remove only what the task itself left there and Git does
  not keep. And it keeps a summary of each Discussion topic, so that agents read the summary and
  the messages after it instead of every message again. Once the messages after a topic's summary
  hold more than `summarize_after_words` (1,500 unless you set it; 0 sends every message in full
  again, also where a summary exists), it writes the summary anew after the Lead has replied. What
  you asked for stays in your own words, apart from the rest: tasks get only that part and your
  later messages, and the Lead gets both. When you edit or delete a message that a summary covers,
  agents read the messages in full again until the next summary. What the Lead told a developer
  because of that message is dropped as well. A summary that does not quote
  you exactly is not kept: Discussion says so under that topic, and Summary shows the line, until
  one is kept. A summary that cannot be written at all, because the operator's program fails or
  its answer cannot be read, is told there in the same way, with the reason. Each quote carries the number of the message it comes from, as in
  `[owner · date · #12]`. When you write in several topics of one task, agents read what the
  summaries quote and the messages after them from all those topics in the order they were
  written, so the summaries stay in use. A topic is still read in full in two cases: for a prompt
  you edited that still takes the summaries as the built-in prompts did before 0.25.3, where its
  summary would put an older word of yours after a newer one; and for a summary saved before 0.25.3
  with a quote that cannot be traced to exactly one of your messages, until a new summary of the
  topic is written. Work never waits for the operator. To have build results removed after every
  delivered task, give the project a cleanup command, described under Full disk.
- **Full disk.** Before a task starts, ktask-mk4 looks at the disk with the project's folder.
  When more of it is in use than `disk_limit_percent` in project.yaml says, 75 if you do not
  set it and 100 at most, the project's cleanup command runs, if it has one. If the disk is still
  over the limit, the task waits in the queue and you read why; no attempt is used up. Free
  space, raise the limit or set it to 0, which turns the check off, then press Run. A task that
  is already being worked on goes on.

  A project can clean up by itself: set `cleanup:` in its project.yaml to a shell command, such
  as `cleanup: cargo clean -p my-crate`, which removes the build results of that package and
  keeps the compiled dependencies. A project added before 0.18.0 has no such line, so add one.
  The command runs in the project's folder after each delivered task (including Mark done),
  and when the disk is over the limit, before a task waits. A failure stops nothing: `status`,
  Current and Projects say what went wrong while the newest cleanup failed, until the command
  works again or you change it. A failure that was followed by a cleanup that worked is still told, with the words that the
  command has worked since, until you press Run.
- **Usage limits.** When a provider refuses work because a limit is reached, the step waits and is
  shown as waiting (◷), with the time of the next check. Work goes on by itself at that time.
  `l` on any screen, or `ktask-mk4 check-limit`, asks the provider at once, for example after a
  reset or an upgrade. Choosing another model in Settings also ends the wait: the step starts
  anew with that model, on the work as it is. A changed model counts from the next turn on,
  without a restart. Pause and Stop work while something waits.
- **Shutdown.** `ktask-mk4 shutdown` ends every ktask-mk4 process that uses this state folder, such as
  before an upgrade or before you turn the computer off. It works from any folder and for all
  projects. Running tasks are paused, so `run` continues each at the same step with its files. A
  reply of the Lead ends, and the Lead takes your message up again by itself when you next press
  Run or open the screens. Screens and editors
  close, and each terminal says in which file the text is that you had not sent or saved.
  Commands that wait for input or for a server end without having changed anything. Nothing new
  starts meanwhile. The command returns when all have ended. What has not ended after 30 seconds,
  such as a commit hook that takes long, is named, and the command fails.
- **Nothing is left behind.** Each step has a `/tmp` of its own, which is removed after the step.
  The branches of a delivered task are removed too: its work is one commit on the base branch.
- **Health.** The list of projects and `ktask-mk4 stats` say in one sentence whether it is time for a
  bug hunt or a refactoring. It compares the last ten delivered tasks with the ten before: the
  faults found in their results, and how often work went back to the developer. When it is time,
  the matching prepared task appears in Incoming, and you decide.
- **Prompts.** Every instruction to a model is a file: screen 9 (Settings), or `ktask-mk4 files`. Each step keeps
  the exact prompt it was given. The agent CLIs add system prompts of their own, and they read
  the project's AGENTS.md or CLAUDE.md.
- **Metrics.** `ktask-mk4 stats workflow` compares results by workflow version; also by prompts, model,
  complexity and week. Among them: how many findings were duplicates, how long one complete
  run of the full check takes, and how the Lead's suggestions fare: how many its delivered tasks
  filed into Incoming per task, what share of those you decided on you rejected, and how many the
  Lead rejected itself (not part of your share). To see whether an edit of the follow-up rule or
  of the report prompt, or another model for the Lead, brought better suggestions, use
  `ktask-mk4 stats report`: it compares only the suggestions that the Lead's reports made, with a
  row for each version of the report prompt and each model. `ktask-mk4 stats` and `ktask-mk4 stats week` add the project as a whole: the
  backlog (every task that is neither done nor cancelled), its growth in the week, and the line
  coverage. For coverage, name a command under `checks: coverage:` in project.yaml that runs
  the tests and writes an lcov report to the file named in `$KTASK_MK4_COVERAGE`. It runs after a
  delivery, at most once in `coverage_every_days`, and never holds up a task. When the newest
  measurement fails, `status`, the screens and the line coverage in the statistics say so and why,
  until the command works again or you change it.
- **Protected tests.** List files or folders under `protected:` in project.yaml. A task that
  changes them waits, finished, until you approve exactly that change.
- **Prepared tasks.** `tasks/` holds tasks such as `simplify` or `dependencies`. Add one with
  `ktask-mk4 add --prepared simplify`, or put `simplify: every 20 tasks` under `schedule:` in
  project.yaml. Each delivers its one best improvement instead of a list of findings. ktask-mk4 looks
  at the schedule when it runs. Put your own `.md` files into `tasks/` beside config.yaml.
- **Moving, backup and analysis.** Pause the project; then `ktask-mk4 export FILE`, or `e` on the
  list of projects, writes everything about it to one file: the queue, Incoming, the history with
  its logs and metrics, the discussions, the Lead's memory, every setting and the unfinished work.
  It needs no connection. `--no-logs` leaves out the logs and demonstrations. The file is not
  encrypted: use `ktask-mk4 export - | gpg -c > FILE`. While the Lead is answering in Discussion,
  the export is refused, unless the answer waits for a usage limit.
  `ktask-mk4 import FILE REPOSITORY`, or `i`, adds the project on another computer. The file does
  not replace your repository: import needs a checkout of it, and brings back the branches of
  unfinished tasks. The project works as it did before: where the texts for all projects differ on
  that computer, or came with another version of ktask-mk4, it keeps those it came with, shown as
  `imported`. It always keeps the ones behind its own texts, also where they are the same on both
  computers, so that a later edit there does not change what a reset returns to. A setting that your
  file leaves out is written into it if this version would choose another value; a file that no
  line can be added to is written anew, without its comments.
  `ktask-mk4 files reset NAME` gives up the text in effect and says which one counts now. What it
  removes depends on what `ktask-mk4 files` shows for that name: `this project` and `imported` are
  texts of this project only, and the other projects keep theirs; `edited` is your text for all
  projects on that computer, and a reset removes it for every one of them. So look before you reset
  a second time. A message that the Lead had not answered yet is answered when you press Run or open the screens
  there, or with your next one.
  To analyze a project, unpack the file. This shows the steps of task 42, their time and tokens,
  and the folder with the log of each:

      tar -xzf example.tar.gz
      sqlite3 -readonly -header project.db "SELECT step, model, state, finished - started AS
        seconds, input, cached, output, dir FROM steps WHERE task = 42 ORDER BY id"
      less artifacts/task-42/00310-implement/log.txt      # artifacts/ and the dir of a step

  In `project.db`, `tasks` holds the queue, Incoming and the history, told apart by `state`;
  `topics` and `messages` hold the discussions; `versions` holds the exact prompts and workflows
  that were used. Times are Unix seconds, and [src/schema.sql](src/schema.sql) explains the
  rest. A step's folder also has the `prompt.md` and the raw `output.jsonl`; `runner.log` has the
  errors of the background runner. The settings in effect are the project's own files beside
  `project.yaml` and, for everything else, the files in `inherited/`. `overridden/`
  has the texts for all projects that the project's own files replace, to which a reset returns.
  `effective/` has every value that was read from `config.yaml` and `project.yaml`, also for what those leave out; models in
  project.yaml come before those in config.yaml.
- **Discussion.** One screen for the project. A topic is about the project or about one task:
  `d` on a task opens its topics, and a topic started there belongs to it. Topics stay in the
  order they were started; one with new messages is marked. After a look at another screen,
  Discussion opens the topic you left, at its newest message.
  The developer of a task reads what you say in its topics and what the Lead adds for it, also when
  nobody works on the task at that moment, or it still waits in Incoming. The Lead reads the same
  before it starts or rejects an item from Incoming by itself. What you say about the project goes
  into the Lead's memory.
  When you ask for work, the Lead adds the task to the end of the queue as yours, also for another
  of your projects, and the reply names its number, so that you can change, move or cancel it. If
  the queue has such a task already, the reply names that one instead. If what you ask for
  waits in Incoming, also in another project's, the Lead moves it to the queue as approved by you,
  and adds to its goal what you want of it beyond what it says. What you still want from a task
  that is delivered or cancelled becomes a new task. If the Lead cannot reply, the topic says why
  until the Lead tries again. A message without an answer, because the reply was
  shut down, the computer went off or the reply failed, is taken up again when you press Run (Resume
  after a pause) or open the screens. While the queue works there is no Run to press: write again
  then, if the reply failed. When nothing else can run, Run waits for an answer about a blocked task, and
  goes on with that task if the answer unblocks it.
- **Versions.** Every screen shows ktask-mk4's version. Each change raises it by semantic versioning,
  and each task that changes a versioned project must raise that project's version as well.
  Fixes and maintenance raise the patch, new functionality raises the minor, and major increases
  require an explicit request. Before delivery, every bundled workflow has the developer inspect
  the actual version files against the integrated base, correct any missing or stale increase,
  then run the full check. Repairs and retries keep one increase per task. Projects without a
  versioning system need no version file.
- **Source control.** ktask-mk4 works in the project's folder itself, which must be a Git repository,
  on a branch `ktask-mk4/task-N` per task. Each task starts from the newest base branch and is
  delivered as one commit on top of it, after the newest base is merged in and the full check
  passed on the result. Should the check or a commit hook of the project change files, the
  developer deals with that first, so that only checked files are delivered. `deliver: push`
  takes the base from origin and pushes the commit there; a task is done only when origin has
  it. `deliver: local` commits to the base branch in the folder and pushes nothing. Between
  tasks the folder is on the base branch with everything that is delivered. The folder belongs to ktask-mk4 while it runs: to work on the project yourself,
  use another clone. Changes that nobody committed are never thrown away: ktask-mk4 stops and names
  them.

## Updating an installed ktask-mk4

End everything that runs, from any folder:

    ktask-mk4 shutdown

Then, in a clone of ktask-mk4 outside the registered project folders:

    git pull --ff-only origin main
    cargo install --path . --locked --force
    ktask-mk4 --version

Start each project again that should go on; `ktask-mk4 projects` lists them:

    ktask-mk4 -p example run --detach

Projects, tasks, history and memory stay where they are, and there is nothing to import. New
default prompts and workflows count at once, except where you edited one: your edit stays in
effect. Settings and `ktask-mk4 -p example files` tell you when a built-in prompt has changed
since your edit. For edits whose original built-in text is unknown, ktask-mk4 remembers the
first built-in text it sees and warns about changes from then on.
Read today's built-in prompt with `files built-in NAME` or **Built-in prompt** in Settings.
Use **Text in use** to return to your copy. Edit it as usual to take in the changes you want,
then use `files taken-in NAME` or **Mark taken in** to clear the notice. This marks the copy in
use as up to date, for all projects if it is your shared edit, or for this project if it is
its own or imported copy. `files reset NAME` gives up the copy in use.

Coming from a version before 0.11.0, check this once, as far as it still applies:

- It has no `shutdown`, and the new version does not see its processes. Pause every project,
  close the screens, and end what is left with `kill`, once, before you install.
- An edited workflow needs the new `version` step after `integrate` and before the final full
  check, and the `full` step of `end-to-end` and `reviewed` needs `once_reviewed: check` for
  repairs to be reviewed without waiting for the full check. Merge them in, or reset the file.
- A project with a `focused` check and no `full` one no longer delivers. Set `full` in its
  project.yaml, which may be the same command, before you resume it.
- The full check may run once more on files it passed before.

## Coming from the old ktask

`scripts/migrate-from-ktask` brings the open tasks of one project over. Finished tasks stay in
the old ktask.

    scripts/migrate-from-ktask review ~/Projects/example
    # read ~/ktask-mk4-migration/example/table.md; edit or delete task files you disagree with
    scripts/migrate-from-ktask load ~/Projects/example

`review` registers the project with ktask-mk4 with the checks, base branch and delivery the old ktask
had, exports its open tasks, and lets an AI look at each one against the current code: drop it,
merge it with others, or keep it, rewritten as a ktask-mk4 task. The table gives every old number
its verdict and reason. `load` puts your own tasks into the Queue and the surviving findings
into Incoming. The instructions for the review are the prompt `migrate-review`, which you can
edit like every other. First let the old ktask finish its running task on that project, and do
not run it there again.

Everything is in `~/.local/state/ktask-mk4`: settings, edited prompts, and for each project its
database, memory and the full record of every step. Logs of finished tasks go after
`keep_logs_days`.
