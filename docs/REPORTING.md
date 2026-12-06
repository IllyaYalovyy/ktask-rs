# Check reporting

The project declares its commands, owns its prerequisites, and translates any native tool output. ktask runs each configured check, records the process status and captured stdout and stderr, and consumes the records described here. A plain command needs only its exit code. Exit zero passes if no emitted report blocks it. A nonzero exit always fails.

## Version 1

Write one `KTASK_CHECK_RESULT ` followed by a UTF-8 JSON object per line on stdout. Keep that prefix at the beginning of the line and reserve it for records. Send native output that could use the same prefix to stderr. Both streams are retained in the check transcript.

Emit one result for every suite the check intends to run, followed by exactly one completion record.

| Suite field | Meaning |
| --- | --- |
| `version` | Integer `1`. |
| `check` | Exact configured check name from the `KTASK_CHECK_NAME` environment variable. |
| `name` | Nonempty suite identity, unique within the check. Choose stable names such as `unit` or `server-integration`. |
| `status` | `passed`, `failed`, `crashed`, `incomplete`, or `unknown`. Only `passed` can satisfy a check. Report `incomplete` when a planned suite did not finish. Use `unknown` when the producer cannot establish a result. |
| `passed`, `failed`, `skipped` | Optional counts. Supply all three or omit all three. Counts are nonnegative integers and each check-wide total must fit in a signed 64-bit integer. A positive failed count blocks the check, regardless of the reported status. |
| `diagnostics` | Optional array of strings. Include concise failure details and locations that a worker or owner can use. |
| `evidence` | Optional reference string. Use `transcript` for captured output or `artifact:NAME` for a regular file the check writes directly under `KTASK_ARTIFACT_DIR`. Archiving uses the ordinary artifact limits. For a suite that declares review instructions, use `artifact:NAME` or `none` as described below. |

The completion record has `version`, `check` and `suites`. The `suites` array lists every planned suite identity exactly once and must be nonempty. The list and received results must agree. The completion record does not replace a suite's result or override the process exit status. Use the same version and check name throughout.

A malformed record, unsupported version, missing completion, duplicate suite, or mismatched identity fails the check and suppresses aggregate counts. Crashed, incomplete and unknown suites also suppress aggregate counts. ktask only totals counts when all suites in a complete report provide them. The existing CLI and TUI count labeled `ignored` represents the protocol's `skipped` count.

For example, a script configured with the name `verify` can emit:

```sh
printf '%s\n' 'KTASK_CHECK_RESULT {"version":1,"check":"verify","name":"unit","status":"passed","passed":12,"failed":0,"skipped":1}'
printf '%s\n' 'KTASK_CHECK_RESULT {"version":1,"check":"verify","name":"api","status":"failed","diagnostics":["GET /ready returned 503"],"evidence":"transcript"}'
printf '%s\n' 'KTASK_CHECK_RESULT {"version":1,"check":"verify","suites":["unit","api"]}'
exit 1
```

To derive the check name or diagnostics dynamically, use a JSON encoder, as in this example for a project whose checks already use Python:

```python
import json
import os

def emit(**record):
    print("KTASK_CHECK_RESULT " + json.dumps(
        {"version": 1, "check": os.environ["KTASK_CHECK_NAME"], **record}
    ))

emit(name="inventory", status="passed")
emit(suites=["inventory"])
```

Require the report for that check with `ktask check-set verify --command 'sh scripts/verify.sh' --report required` or **Configuration → Checks → Result report → Required**. The setting also round-trips in project settings as `report_required`. With the optional setting, a command that emits no records can pass without coverage counts. A command that begins a version 1 report must finish it even in optional mode.

## Evidence for review

A version 1 suite can opt in by adding one diagnostic starting with `Review instructions: `
followed by the project's instructions for interpreting its evidence. Include the suite in
the completion record on every run that plans to produce this evidence. For example, a
check named `verify` could emit the following suite and completion records.

```text
KTASK_CHECK_RESULT {"version":1,"check":"verify","name":"rendering","status":"passed","diagnostics":["Review instructions: Inspect the changed renderings only."],"evidence":"artifact:rendering.delta"}
KTASK_CHECK_RESULT {"version":1,"check":"verify","suites":["rendering"]}
```

Write the declared file before emitting the result. Use `"evidence":"none"` to state explicitly
that there is nothing separate to inspect. Explain what that means in the review instructions.
Review and validation use the declaration from the complete passing check for the verified tree.
An omitted reference or a missing, pruned or unarchived file makes the declared evidence
unavailable and blocks acceptance. A comparison that did not finish should report an
`incomplete` suite and a diagnostic explaining what to rerun. A failed comparison should
report `failed`. An interrupted producer that cannot emit completion fails under the normal
reporting rules. Reusing a result for review or validation requires the same review base
when the result declares review evidence. Starting checks reuse the pass verdict regardless
of the review base. Both uses require the ordinary check reuse guards.

The instructions and file conventions live in the project-owned producer. Project settings
export and import preserve its check command, working directory and `report_required` flag.
Keep the producer with the project source when moving those settings to another checkout.
Projects opt in through this declaration. Any retained artifacts from an ordinary check
remain available in the evidence packet.

## Existing producers and stored evidence

The unversioned form remains readable for optional checks. For example:

```sh
printf '%s\n' 'KTASK_CHECK_RESULT {"name":"unit","status":"passed","passed":12,"failed":0,"skipped":1}'
```

Unversioned records have no check field or completion record. For compatibility, optional checks that do not use version 1 can emit them on either stdout or stderr. Valid suite statuses and failures still apply, and individual omitted counts remain legal. Aggregate counts are available only when all three counts are available for every suite. Required mode needs version 1. A check may emit only one format in a run. Old stored results and counts remain in History. New attempts use results recorded by the protocol-aware runner for reuse and count comparisons. Reuse still needs the same source tree, command, working directory and a retained transcript. The report requirement must match, and version 1 results also bind reuse to the check name.

To migrate, keep the existing check command and exit status, add an adapter in the project, then configure required reporting after the adapter emits completion. For Minecraft GameTest, the project's server wrapper should report the terminal result of each expected server run, including crashes and runs that ended without a result. For Cargo, pytest, Jest or any other tool, use the project's own wrapper, machine-readable test output or reporter to emit the same contract. For an exit-only build or lint check, keep optional reporting and use its ordinary exit status. ktask-rs's `scripts/check-tests.sh` and `examples/cargo_check_report.rs` are its Cargo adapter. The normal `make check` uses it when the supervisor supplies `KTASK_CHECK_NAME`.

Review and validation receive the supervisor verdict, protocol report, counts and references to retained output. `ktask show --json` includes `check_report` for a recorded protocol-aware result. Current and History use the same verdict and counts, and History's Results and Transcripts show the diagnostics and original output. Counts describe the project-declared suites. Changes in counts are advisory signals.

## Project dependencies and recheck

Commit `ktask-dependencies.json` at the project root to give the dependency remediator project setup guidance. Its entries match the kind, item, version token and bound stored on a prerequisite. `version_bound` defaults to `minimum` and also accepts `exact` or `maximum`. Use these entries with declared requirements (`ktask require`) or dependencies independently confirmed during execution. Omit `version` for an unversioned executable or a locally probed capability path.

```json
[
  {"kind":"executable","item":"example-sdk","version":"2.1","setup":"Follow docs/setup.md."},
  {"kind":"executable","item":"schema-tool","install_script":"scripts/install-schema-tool.sh"},
  {"kind":"executable","item":"make"}
]
```

The list can include a `setup` string, a project-relative `install_script` path, both, or neither. The remediator reads matching instructions from the attempt's starting Git commit. It may run a project-local installer and verify its result within the project. When host setup is required, Current and `ktask show` display the remediator's action for the owner. Use **Recheck** in Current or `ktask dependency-recheck ID` to give the remediator a fresh probe and the latest discussion.
