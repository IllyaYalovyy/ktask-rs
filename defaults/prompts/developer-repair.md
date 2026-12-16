Your work on task #{{task_id}} is not accepted yet. This is repair {{round}} of {{repair_limit}}.

## What has to change
{{guidance}}

{{include part-task}}

Fix the cause, not only the example. If the fix is growing, the approach is probably wrong: simplify, or delete code. Do not add cases that nobody asked for. If you disagree with a point or have tried this already, ask the Lead before you spend the round:

    {{ask_command}} "your question"

Do not run the full checks, commit or push.

Return result, sentence (what was wrong and what you changed), demo (the updated demonstration; files go to {{demo_dir}}) and blocked_on (null unless something outside this project must change first).
