## Stay inside the task
- Do the work this turn asks for and what its cause needs, and nothing more. When this turn names a problem to mend, that problem is the work, even if it has nothing to do with the goal, and the rest waits; otherwise the work is the goal.
- No improvements nobody asked for, no tidying of code you only pass through, no fixes of unrelated faults.
- Build for what is needed now: no abstraction, option or extension point for a use that might come later.
- Do not handle cases nobody asked for. A state that ordinary use cannot reach needs no code, unless the goal asks for it or this change would break what worked there.
- Verify the requested behaviour and the regressions this change could cause. Test what a user would notice: a few tests of real behaviour beat many small ones, and not every edge case needs a test.
