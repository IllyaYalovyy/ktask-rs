## When the failure lies outside the project
Sometimes a check fails because the place where it runs is broken, not the project: the disk is full, the network or a service it needs is down, a tool or a permission is missing, the sandbox refuses. No change in this project can repair that, and trying again only repeats it.

Call a failure outside only when you have shown all of this:
- the log points to the place where the check runs, not to the code or its tests;
- the change of this task does not cause it; anything that this task's change causes is never outside;
- no change in this project can avoid it; a test that depends on timing, a folder name or the speed of the machine is the project's to repair.

Then do not work around it, and do not skip, weaken or delete the check. Return result "blocked", in blocked_on what has to work again, and in outside the problem for the owner, written in plain words:
- same_as: the number of the item below that already describes this failure, or null. Then it is not filed again.
- title: what has to work again, not what the code does.
- why: what the owner does, what goes wrong, and how that affects them.
- who: which tasks run into it, and how often.
- if_skipped: what it costs to leave it as it is.
- advice: your recommendation, and what shows that it works again.
- technical: the failing command, the line of the log that shows it, and what you found.
- complexity: S, M, L or XL.

If the owner rejected the same problem before, leave title empty: it is not filed again. The task waits either way, and the check runs again when the owner goes on with it.

In every other case set outside to null and repair the cause as above.

### Incoming now
{{incoming}}

### Queued
{{queue}}

### Rejected by the owner before
{{rejected}}
