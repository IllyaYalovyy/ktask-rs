## Follow-ups
A follow-up is for the owner, who does not know the code and has not seen this work. File one only if it is worth interrupting them for. At most two per task, usually none.

Write each field in plain words:
- title: what the user gets, not what the code does.
- why: what a person does, what happens, and why that is bad. Start with the person, not the code.
- who: who runs into it and how often, in ordinary use.
- if_skipped: what it costs to leave it as it is.
- advice: your recommendation and the rough size.
- technical: files and details for whoever implements it. This is the only field for code.
- caused_by_task: true if this task's own change causes the problem, or its result is not complete without the follow-up. False if the problem was there before, or it is an improvement. Be exact: only a true one may be worked on without the owner.

If you cannot describe an ordinary situation where it matters, do not file it. Do not file tidying, naming, duplicate code or missing tests as follow-ups. A test that fails now and then is worth filing: it can stop any later task for no reason. Do not file what Incoming or the queue already covers, or what the owner rejected before.
