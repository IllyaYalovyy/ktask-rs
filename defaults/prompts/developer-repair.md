Your work on task #{{task_id}} is not accepted yet. This is repair {{round}} of {{repair_limit}}.

## What is wrong
The Lead has checked these and left out what does not matter.

{{guidance}}

{{include part-task}}

You know this code best, so you decide how to fix it. Look for the cause behind each problem, not only the example. If you are adding special cases one after another, the approach is probably wrong: step back and find the design in which the problem cannot occur.

{{include part-scope}}

{{include part-environment}}

A report can be mistaken. Reject it, with your reason, if it is not true, if it is a matter of taste, or if following it would cost something the goal asks for. If you are stuck, ask the Lead before you spend the round:

    {{ask_command}} "your question"

Do not commit or push.

Return:
- result, and blocked_on (null unless something outside this project must change first).
- sentence: what the user can do now, with the repair.
- demo: the updated demonstration of the whole result; files go to {{demo_dir}}.
- answers: for each problem above, problem (its title) and answer: what you changed and what shows it, or why you reject it.
- environment: what needs a special environment, as above; usually an empty list.
