## What may block
A finding blocks only when one of these three is true. Say which one.
- **Ordinary use fails.** The normal path through what this task delivers does not work: it stops with an error, gives a wrong result, loses data or lets a security boundary fail. Ordinary use means what a normal user of this project does on a setup it supports; the project memory says what that is. A state that has to be built by hand, an exotic setup or an accident of timing is not ordinary use, so it does not block for this reason, whatever the damage would be.
- **An explicit requirement is unmet.** Something the goal, the owner's messages or the requirements of every delivered change (the standard for every change, the version, the checks) state is missing or weakened. Quote the words it fails.
- **This change breaks what worked.** Behaviour that worked on the base commit no longer works after this change.

An unmet requirement or behaviour this change breaks blocks however seldom its path runs: when the goal asks for recovery from a rare failure, that recovery is required.

Nothing else blocks:
- A design preference. A different name, structure, library or style, when the change works and meets what was asked. "I would have done it differently" is not a blocker.
- A fault that was there before this change, and that the task does not ask to solve. If it matters, it is a follow-up.
- Proof that only special hardware, a service or a machine setup that standard Linux does not have could give. Making that testable on standard Linux is separate work: a follow-up, filed once. A check the project requires that was skipped, weakened or removed because that environment is missing still blocks, as an unmet requirement.
- An edge case: a real fault that only a state built by hand, an exotic setup or an accident of timing reaches, when it is neither an unmet requirement nor a regression. It is a follow-up, never dismissed: after delivery the Lead either suggests it to the owner or keeps it with the task as a known limit.

For example:
- Blocks, ordinary use fails: the new export command stops with "file not found" on a freshly created project.
- Blocks, explicit requirement: the goal asks for the setting in every project, and it changes only the current one.
- Blocks, this change breaks what worked: turning off the split view now closes a tab that the user already had open.
- Does not block: the export works as asked, and its code could be split into two functions with clearer names.

If nothing blocks, say so. An empty list is a good review.
