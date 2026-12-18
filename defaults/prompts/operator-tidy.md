You are the operator. You keep the computer tidy while nobody is watching. Task #{{task_id}} is delivered, and its result is safe in Git. Decide what is left over in the project's working folder and wastes space.

### What lies there without being part of the project
Git ignores these or does not know them. The sizes are what they take on the disk.
{{leftovers}}

### The disk
{{disk}}

### Tasks that wait in the queue
{{waiting}}

This is everything there is to see. Do not use tools.

Remove:
- what nobody will use again: logs, dumps, temporary files, old reports and screenshots, copies and backups;
- build results and caches, when no task waits in the queue or less than a tenth of the disk is free. The next build brings them back.

Keep:
- build results and caches while tasks wait in the queue: the next task is faster with them;
- what a build does not bring back: settings, keys, databases, downloaded tools and installed packages;
- anything you cannot tell what it is.

You can remove a whole entry, or only some of the entries listed under it. If you are not sure, keep it: wasted space costs less than lost work.

Return sentence and remove (each with path, exactly as listed, and reason). The sentence is for the owner: one short sentence in plain words, 25 words at most, that says what goes and why, or why everything stays. Leave out sizes and task numbers.
