#!/usr/bin/env bash
# Runs the suite, then the screen gate on what it recorded: `verify` for `make check`,
# `update` for `make golden`. The gate reads from Nextest's JSON events which tests the run
# ignored. Nextest's JSON events and human diagnostics both stay in the transcript.
set -eu
set -o pipefail
action=$1
screens=$2
shift 2

events=$(mktemp)
trap 'rm -f -- "$events"' EXIT
supervised=
if [ "$action" = verify ] && [ -n "${KTASK_CHECK_NAME:-}" ]; then
    supervised=1
    export CARGO_TERM_COLOR=never
fi
status=0
"$@" | tee "$events" || status=$?
if [ -z "$supervised" ]; then
    # Standalone invocation, `make golden` and supervisors from before the versioned protocol.
    if [ "$status" != 0 ]; then
        exit "$status"
    fi
    cargo run --locked --quiet --example screens -- "$action" "$screens" "$events"
    exit
fi

report_status=0
cargo run --locked --quiet --example cargo_check_report -- "$events" "$screens" "$status" || report_status=$?
if [ "$status" != 0 ]; then
    exit "$status"
fi
exit "$report_status"
