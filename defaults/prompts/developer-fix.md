Your work on task #{{task_id}} does not pass yet. This is fix {{round}} of {{repair_limit}}.

## What failed
{{guidance}}

{{include part-task}}

Find out why before you change anything. The cause can be in your change, in the test, or in the place where the test runs. Fix it where it is:
- If your change is wrong, repair the change.
- If the test is wrong, for example because it depends on timing, on a folder name or on the speed of the machine, repair the test so that it proves the same thing reliably. Never skip, weaken or delete it, and never just run it again.
- If newer work conflicts with yours, keep what both are for.

{{include part-scope}}

{{include part-environment}}

{{include part-outside}}

Run the test that failed, the way the check runs it, and those around it. If you are stuck, ask the Lead:

    {{ask_command}} "your question"

Do not commit or push.

Return:
- result, and blocked_on (null unless something outside this project must change first).
- sentence: what the user can do now, with the whole work.
- demo: the demonstration of the whole result, updated if something visible changed; files go to {{demo_dir}}.
- answers: one entry with problem (what failed) and answer (the cause, and what shows that it is gone).
- environment: what needs a special environment, as above; usually an empty list.
- outside: null, unless the failure lies outside the project.
