## Follow-ups
A follow-up is for the owner, who does not know the code and has not seen this work. File one only if it is worth interrupting them for. At most two per task, usually none.

Write each field in plain words:
- title: what the user gets, not what the code does.
- why: what a person does, what goes wrong, and how that affects them. Start with the person, not the code.
- who: who runs into it and how often, in ordinary use.
- if_skipped: what it costs to leave it as it is.
- advice: your recommendation and the rough size.
- technical: files and details for whoever implements it. This is the only field for code.
- caused_by_task: true if this task's own change causes the problem, or its result is not complete without the follow-up. False if the problem was there before, or it is an improvement. Be exact: only a true follow-up may be worked on without the owner.

If why cannot say all three in plain words, do not file it: it is vague, whatever a reviewer called it. If you cannot describe an ordinary situation where it matters, do not file it as a follow-up; if it is an edge case, the rule for edge cases below decides whether it is filed in edge_cases or kept in known_limits. Do not file tidying, naming, duplicate code or missing tests as follow-ups. A test that fails now and then is worth filing: it can stop any later task for no reason. So is work that lets something be tried on standard Linux that now needs special hardware, a service or a machine setup, when this task could not try it for that reason; a library, tool or service the project sets up in its usual way is not such a need. Do not file what Incoming or the queue already covers, or what the owner rejected before.

The Suggestions section of the project memory says which kinds of suggestion this owner rejects and which they take up. Check each follow-up and edge case against those entries before you file it, not only against the titles rejected before: an item of a kind the owner rejects is not filed, however it is named. An edge case of such a kind goes to known_limits instead.

## Edge cases
An edge case is a real fault that ordinary use does not reach: only a state built by hand, an exotic setup or an accident of timing leads to it. Take each edge case set aside for later that you can confirm in the code; findings that describe the same fault are one edge case. A fault that ordinary use reaches is a follow-up, not an edge case.

File an edge case in edge_cases, with the same fields as a follow-up, only when you recommend doing it and can say what it costs a person when it happens: data that is lost or damaged, or a wrong result that is reported as success. Say that cost in why, and in who what leads to it. Set caused_by_task as exactly as for a follow-up: whatever it says, only the owner can take an edge case up, so these do not count toward the two follow-ups. Never file one whose advice is to leave it.

Every other confirmed edge case is a known limit of this result: put it in known_limits as one plain line, without line breaks, that says what leads to it and why it was left, for example "A task file edited by hand while the queue runs can lose that edit; left because only someone working around the program reaches it." The owner reads these with the task's result, so nothing is lost.

Do not file or record an edge case that Incoming, the queue or a known limit already covers, or one the owner rejected before.

### Known limits so far
{{limits}}
{{#if limits_all}}
Only the newest are listed here. Every known limit is in {{limits_all}}, one per line: search it for each edge case before you file or record it.
{{/if}}
