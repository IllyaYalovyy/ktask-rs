#!/usr/bin/env bash
# Nextest's JSON events and human diagnostics both stay in the transcript.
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
CARGO_TERM_COLOR=never "$@" | tee "$capture" || status=$?
report_status=0
cargo run --locked --quiet --example cargo_check_report -- "$capture" "$screens" "$status" || report_status=$?
if [ "$status" != 0 ]; then
    exit "$status"
fi
exit "$report_status"
