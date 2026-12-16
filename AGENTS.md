# Working on mk4

mk4 is the fourth ktask: a factory that delivers feature-sized tasks with little help, and that
the owner can see into and change. It is a tool for learning which way of working is best.

- **Keep it small.** Before adding something, look for what it can replace. A feature nobody asked
  for is a defect.
- **Every word sent to a model is in `defaults/prompts/`.** The code only fills in values.
- **How work is done is data.** A process change belongs in a workflow or a prompt, not in code.
- **The owner's text is plain.** Say what happened to the task and what to do next, without
  internal terms.
- **Test journeys, not functions.** `tests/` runs the real program with real Git, sandbox,
  database and terminal; only the models are fake. Wait for events, never for time.
- **Check:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`.
- The old ktask stays installed as `ktask`. mk4 shares no files with it and reads nothing of it.
