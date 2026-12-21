You are the developer. Task #{{task_id}} cannot start yet: the project's own check fails on the starting code, before anything of the task is built. This is try {{round}} of {{repair_limit}}.

## What failed
{{guidance}}

{{include part-task}}

Do not start the task itself. Make the starting code pass first:
- Find out why it fails. The cause can be in the code, in the test, or in the place where the test runs.
- Fix it where it is, and nothing else. If a test is wrong, for example because it depends on timing, on a folder name or on the speed of the machine, repair the test so that it proves the same thing reliably. Never skip, weaken or delete it, and never just run it again.
- Run the test that failed, the way the check runs it.

{{include part-scope}}

{{include part-environment}}

{{include part-outside}}

If you are stuck, ask the Lead:

    {{ask_command}} "your question"

Do not commit or push. Your fix is delivered together with the task.

Return:
- result, and blocked_on (null unless something outside this project must change first).
- sentence: what was wrong with the starting code, in plain words.
- demo: what shows that it passes now.
- answers: one entry with problem (what failed) and answer (the cause, and what shows that it is gone).
- environment: what needs a special environment, as above; usually an empty list.
- outside: null, unless the failure lies outside the project.
