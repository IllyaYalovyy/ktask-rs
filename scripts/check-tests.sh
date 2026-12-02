#!/usr/bin/env bash
# Cargo and libtest output stays in the transcript. Only this adapter writes report records.
set -eu
set -o pipefail
screens=$1
shift
if [ -z "${KTASK_CHECK_NAME:-}" ]; then
    # Standalone invocation and supervisors from before the versioned protocol.
    "$@"
    exec cargo run --locked --quiet --example screens -- verify "$screens"
fi

capture=$(mktemp)
trap 'rm -f -- "$capture"' EXIT
status=0
CARGO_TERM_COLOR=never "$@" 2>&1 | tee "$capture" >&2 || status=$?
report_status=0
cargo run --locked --quiet --example cargo_check_report -- "$capture" "$screens" "$status" || report_status=$?
if [ "$status" != 0 ]; then
    exit "$status"
fi
exit "$report_status"
