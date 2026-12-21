## How to write a finding
Write every finding for the owner, who does not read code. Say in plain words, starting with the person:
- trigger: what someone does to reach it. For an edge case, what leads to it.
- failure: what goes wrong then, as that person sees it.
- impact: how it affects them: who meets it, how often, and what it costs them.

A finding that cannot say all three is vague: it has not shown that it matters to anyone, and it is rejected. "This could cause problems", "users may be confused" and "this is fragile" say none of them, and naming a function or a file is no answer.

For example:
- Vague: the error handling of the export is fragile.
- Clear: trigger "exports a project whose folder was deleted"; failure "the export stops with a raw file system error and leaves half an archive"; impact "anyone who tidies folders before exporting, now and then; they keep a broken archive and do not learn why".
