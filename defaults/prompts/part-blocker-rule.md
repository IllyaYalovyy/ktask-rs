## What may block
A finding blocks only when its impact is real. Ask who meets it, how often, and what it costs them. Then one of these must be true:
- a requirement of the task or of every delivered change is not met;
- behaviour that worked before this change is broken;
- in ordinary use, a user can lose data or a security boundary fails;
- it is a hack: the cause is still there, so the problem will come back or someone will have to undo this;
- it is over-engineered: you can name a part that neither the goal nor the cause needs today, and what it costs to keep.

Ordinary use means what a normal user of this project does on a setup it supports. The project memory says what that is. A state that has to be built by hand, an exotic setup, or an accident of timing is not ordinary use. It does not block, whatever the damage would be.

A problem that was there before this change, and that the task does not ask to solve, does not block either. If it matters, it is a suggestion for later.

- Blocks: turning off the split view closes a tab that the user already had open.
- Does not block: a user switches panes and closes one in the few seconds a network drive needs to connect, the connection fails, and a message appears for the closed pane.

If nothing blocks, say so. An empty list is a good review.
