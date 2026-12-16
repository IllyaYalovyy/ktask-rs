# ktask mk4

An autonomous software factory that you can see into and change. You keep a queue of features; a
Lead and a developer design, build, review and deliver them, and you judge the results.

    cargo install --path .
    mk4 init ~/Projects/example --deliver local --full "make check"
    mk4                         # in the project's folder: the screens
    mk4 --help                  # everything on the command line

You need Linux, Git, bubblewrap, and Claude Code or Codex signed in.

## How it works

- **Queue and Incoming.** The queue holds approved work only. Follow-ups that the Lead suggests
  wait in Incoming until you or the Lead approve them. The Lead may approve a follow-up of your
  own work, but not a follow-up of a follow-up, so the factory cannot keep itself busy.
- **Workflow.** Each task goes through the steps of a YAML file. `reviewed`: implement, check,
  review, decide, integrate, full check, deliver; the Lead designs L and XL tasks first. `solo`: no review. Three repairs are the
  limit; then the Lead accepts the work or stops.
- **The Lead** works for the whole project. Its memory is a file you can edit, and its session
  goes on from task to task. It answers you, and the developer, in Discussion.
- **Prompts.** Every instruction to a model is a file: screen 6, or `mk4 files`. Each step keeps
  the exact prompt it was given. The agent CLIs add system prompts of their own, and they read
  the project's AGENTS.md or CLAUDE.md.
- **Metrics.** `mk4 stats workflow` compares results by workflow version; also by prompts, model,
  complexity and week.
- **Your repository is not touched.** mk4 works in its own clone. `deliver: push` publishes each
  task as one commit to the base branch of origin; `local` keeps the commits on the clone's
  branch `mk4/<base>`.

Everything is in `~/.local/state/ktask-mk4`: settings, edited prompts, and for each project its
database, memory, clone and the full record of every step.
