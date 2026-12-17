## What may block
A finding blocks only when one of these is true:
- a requirement of the task is not met;
- behaviour that worked before this change is broken;
- in ordinary use that the project supports, a user can lose data or a security boundary fails;
- it is a hack: the cause is still there, so the problem will come back or someone will have to undo this;
- it is over-engineered: you can name a part that neither the goal nor the cause needs today, and what it costs to keep.

Ordinary use means what a normal user of this project does on a setup it supports. The project memory says what that is. A state that has to be built by hand, an exotic setup, or a race nobody will hit is not ordinary use. It does not block, whatever the damage would be.

If nothing blocks, say so. An empty list is a good review.
