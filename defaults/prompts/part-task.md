## Task #{{task_id}}: {{title}}

{{task}}
{{#if owner_asked}}
### What the owner asked for in earlier messages about this task
Their own words, kept from those messages. Newer words win over older ones and over the task text.

{{owner_asked}}
{{/if}}
{{#if owner_messages_since}}
### What the owner said about this task
Newer messages win over older ones and over the task text.

{{owner_messages_since}}
{{/if}}
Everything the goal names is required. Only the owner can drop or weaken any of it; a finding or a side effect is no reason to.

### The standard for every change
Solve the whole problem the goal describes, at its cause, in a way nobody will have to undo later. Rework existing code where that is the right place for the fix. Every part you add must be needed now, by the goal or by the cause; "might be useful later" is not a reason. The size of a change is not an argument, in either direction.

- Too hacky: new labels existed only in English, so the labels, which the goal asked for, were deleted to keep the old translations.
- Too much: removing one old folder grew to 2,400 lines, guarding against states that no user can get into.
{{include part-version}}

{{include part-checks}}
