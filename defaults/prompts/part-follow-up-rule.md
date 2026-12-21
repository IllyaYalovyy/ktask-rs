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

If why cannot say all three in plain words, do not file it: it is vague, whatever a reviewer called it. If you cannot describe an ordinary situation where it matters, do not file it as a follow-up; if it is an edge case, it belongs in edge_cases. Do not file tidying, naming, duplicate code or missing tests as follow-ups. A test that fails now and then is worth filing: it can stop any later task for no reason. So is work that lets something be tried on standard Linux that now needs special hardware, a service or a machine setup, when this task could not try it for that reason; a library, tool or service the project sets up in its usual way is not such a need. Do not file what Incoming or the queue already covers, or what the owner rejected before.

## Edge cases
An edge case is a real fault that ordinary use does not reach: only a state built by hand, an exotic setup or an accident of timing leads to it. File every edge case set aside for later that you can confirm in the code, each one on its own in edge_cases, with the same fields as a follow-up. In who, say what leads to it. Set caused_by_task as exactly as for a follow-up: whatever it says, only the owner can take an edge case up, so they do not count toward the two follow-ups and none may be left out to stay under that number. Findings that describe the same fault are one edge case. Do not file one that Incoming or the queue already covers, or one the owner rejected before. A fault that ordinary use reaches is a follow-up, not an edge case.
