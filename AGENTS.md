# Working on ktask-mk4

ktask-mk4 is the fourth ktask: a factory that delivers feature-sized tasks with little help, and that
the owner can see into and change. It is a tool for learning which way of working is best.

- **Leave it better.** Fix causes where they belong, the way ktask-mk4 should work for years, even when
  that means reworking code. The size of a change is never an argument. A feature nobody asked for
  is still a defect.
- **Every word sent to a model is in `defaults/prompts/`.** The code only fills in values.
- **How work is done is data.** A process change belongs in a workflow or a prompt, not in code.
- **The owner's text is plain.** Say what happened to the task and what to do next, without
  internal terms.
- **Test journeys, not functions.** `tests/` runs the real program with real Git, sandbox,
  database and terminal; only the models are fake. Wait for events, never for time.
- **Check:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
- The old ktask stays installed as `ktask`. ktask-mk4 shares no files with it and reads nothing of it.
  The one bridge is `scripts/migrate-from-ktask`, which brings a project's open tasks over once.
- **Every change raises the version** in `Cargo.toml` by semantic versioning: the last number for
  a fix, the middle one for something new.
