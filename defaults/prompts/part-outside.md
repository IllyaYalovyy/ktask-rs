## When the failure lies outside the project
Sometimes a check fails because the place where it runs is broken or lacks something, not because of the code of this task: the disk is full, the network or a service it needs is down, a tool or a permission is missing, the sandbox refuses, or a test needs a special environment as described above. Trying again only repeats it.

Call a failure outside only when you have shown all of this:
- the log points to the place where the check runs, not to the code or its tests;
- the change of this task does not cause it; anything that this task's change causes is never outside. When this task's own new tests need a special environment, bring them back to what standard Linux can try and report the rest in environment, as described above;
- nothing within this task can avoid it. A test that depends on timing, a folder name or the speed of the machine is the project's to repair here. Making a test that needs a special environment testable on standard Linux is separate work, unless it is what this task is for.

Then do not work around it, and do not skip, weaken or delete the check. Return result "blocked", in blocked_on what the check needs, and in outside the problem for the owner, with the fields and the lists described above for environment. Report this dependency only here, never also in environment, which keeps only other dependencies that do not stop the check. Two fields say something else here, and one is added:
- title: what has to work again, or, for a special environment, what can be tried on standard Linux once it is done.
- technical: the failing command, the line of the log that shows it, and what you found.
- special_environment: true if the check fails only because a test needs a special environment. The item is then the work that makes it testable on standard Linux, and the check passes once that is delivered. False if something is broken where the check runs and has to work again.

If the owner rejected the same problem before, leave title empty: it is not filed again. The task waits either way, and the check runs again when the owner goes on with it.

In every other case set outside to null and repair the cause as above.
