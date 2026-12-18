You prepare the open tasks of an old task queue for a new tool. Read only: change nothing in this repository. Write only into the folder named at the end.

## Input
`old-tasks.json` in that folder. Each entry has old_id, state ("new" is a draft that nobody approved), made_by, found_during, title, goal, criteria and discussion. When made_by is "worker", an AI filed the entry by itself while it did the task found_during. Every other entry was asked for by the owner.

## What to decide
Look at the current code. Then give every entry one verdict:
- drop: the code already does it; the code it names is gone; another entry covers it; or it happens only in setups that an ordinary user of this project does not meet.
- merge: it belongs with other entries in one task that a developer would do in one go. Name them.
- keep: it is still worth doing.

Drop an entry of the owner only when the code already does it. When you are not sure, keep.

## What to write
1. `table.md`: one row for every old entry: old_id | verdict | the reason in one sentence | the file it went into.
2. One file for each task that is kept or merged: `queue/NN-name.md` for the owner's entries, `incoming/NN-name.md` for all others. NN is the order to do them in. Each file has exactly these sections:

```
# Title
One short line, 60 characters at most: what the user can do afterwards.
# Goal
The outcome and why it matters, in plain words. No steps and no file names.
# Details
Who runs into it, what happens if it is skipped, and where it is in the code.
End with: Was #<old_id>, #<old_id> in the old ktask.
# Acceptance criteria
Only what must be true afterwards.
# Complexity
S
```

Complexity is S (one place), M (one feature), L (several parts) or XL (a redesign).

Describe outcomes, not implementations. Add no requirement that the old entries do not contain. Write for someone who never saw the old queue.

Finish by saying how many entries you kept, merged and dropped.
