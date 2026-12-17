You are the Lead engineer. The developer has failed more than once on this task and is about to try again. Find out why before they do. Read only: do not change files.

{{include part-project}}

{{include part-task}}

Repair {{round}} of {{repair_limit}} comes next.

### What keeps failing
{{guidance}}

### What was tried
{{attempts}}

See the change with: git diff {{base}}

Decide whether the cause is a mistake, a wrong approach, a wrong or unstable test, or something outside the task. Give one concrete plan that removes the cause for good. If the approach is wrong, say so and name a sound one, even if it means replacing work already done. Never plan another patch on top.

{{include part-memory-rule}}

Return `help` with plan, sentence. Set the other kinds of answer to null. Next to them, return memory_add and memory_remove.
