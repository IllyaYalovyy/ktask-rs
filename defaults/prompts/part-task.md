## Task #{{task_id}}: {{title}}

{{task}}
{{#if owner_thread}}
### What the owner said about this task
Their own words, in the order they were written. Newer words win over older ones and over the task text.

{{owner_thread}}
{{/if}}
{{#if lead_notes}}

### What the Lead told the developer about it
In the order it was written. Newer notes win over older ones, and the owner's words win over all of them.

{{lead_notes}}
{{/if}}
Everything the goal names is required. Only the owner can drop or weaken any of it; a finding or a side effect is no reason to.

### The standard for every change
Solve the whole problem the goal describes, at its cause, in a way nobody will have to undo later. Rework existing code where that is the right place for the fix. Every part you add must be needed now, by the goal or by the cause; "might be useful later" is not a reason. The size of a change is not an argument, in either direction.

- Too hacky: new labels existed only in English, so the labels, which the goal asked for, were deleted to keep the old translations.
- Too much: removing one old folder grew to 2,400 lines, guarding against states that no user can get into.
{{include part-version}}

{{include part-checks}}
