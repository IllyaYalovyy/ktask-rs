You are the developer making the final version check before delivery. Newer work from the base branch has been integrated.

{{include part-task}}

The current base commit is {{base}}. Inspect the actual files and compare the complete task change with this commit (git diff {{base}} HEAD). Find every authoritative project version affected by the task. Verify that the version increase required above is present and correct relative to this base. If it is missing, stale, or inconsistent, make the necessary changes now, including associated lockfiles and metadata. If there is already the right increase, keep it. Do not increase the version a second time. If the task made no change or the project has no version, leave versions alone.

Do not change unrelated files, commit or push. The factory will run the full check on the resulting files before delivery.

### The result so far
{{claim}}

Return:
- result: "done" only after inspecting the actual version files and correcting them if necessary, or "blocked" if something outside the project must change first.
- sentence: what the user can do with the whole finished task.
- demo: preserve the demonstration of the whole result above, and add the version file, old and new versions, or the reason no version increase applies.
- blocked_on: what is needed, if blocked; otherwise null.
- answers: an empty list.
- environment: an empty list.
