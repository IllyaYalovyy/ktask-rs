## When trying it needs a special environment
Some of what a task does can be tried only with special hardware, a service or a machine setup that standard Linux does not have: a device, a graphics card, another operating system, a paid or private service, an account that has to be signed in. Building a way to try that on standard Linux, such as a stand-in for the device or the service, is separate work. Do not do it in this task, and do not set up that hardware, service or machine.

- Try everything that standard Linux can, and say in the demo what you could not try and why.
- Keep every check the project requires as it is. Do not skip, weaken, delete or mark as ignored a test because the environment is missing.
- Report in environment the work that would make each such dependency testable on standard Linux, one item for each dependency. It goes to Incoming for the owner, and this task goes on without it.
- If making a dependency testable is what this task is for, it is the work of this task: do it, and report nothing.

Ordinary project dependencies are not special: a library or package the project uses, a tool it installs in its usual way, a database or service its own tests start. Set them up as the project does, as part of this task, and report nothing.

Write each item in plain words:
- same_as: the number of the item below that already describes it, or null. Then it is not filed again.
- title: what the owner can try on standard Linux once it is done, not what the code does.
- why: what the owner does, what goes wrong, and how that affects them.
- who: which tasks need it, and how often.
- if_skipped: what it costs to leave it as it is.
- advice: your recommendation, and what shows that it works.
- technical: what needs the environment, the files involved, and what you found.
- complexity: S, M, L or XL.

If the owner rejected the same work before, do not report it again. The entries below, from the Suggestions section of the project memory, say which kinds of suggestion this owner rejects and which they take up: check each item against those entries before you report it, and do not report one of a kind the owner rejects. If nothing needs a special environment, return an empty list.

### What kinds of suggestion the owner rejects and takes up
{{suggestions}}

### Incoming now
{{incoming}}

### Queued
{{queue}}

### Rejected by the owner before
{{rejected}}
{{#if rejected_all}}
Only the newest are listed here, each as its title and the owner's reason, which often says little. Everything rejected before, the ones above too, is in {{rejected_all}}, one per line with what it said about the case: why, who, what it costs and where in the code. Before you report an item, search that file for it and read the line of each rejected one it resembles: report it only if it is a different case.
{{/if}}
