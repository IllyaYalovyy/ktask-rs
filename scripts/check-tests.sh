#!/usr/bin/env bash
# Cargo and libtest output stays in the transcript. Only this adapter writes report records.
set -eu
set -o pipefail
if [ -z "${KTASK_CHECK_NAME:-}" ]; then
    # Standalone invocation and supervisors from before the versioned protocol.
    exec "$@"
fi

capture=$(mktemp)
trap 'rm -f -- "$capture"' EXIT
status=0
CARGO_TERM_COLOR=never "$@" 2>&1 | tee "$capture" >&2 || status=$?
cargo run --locked --quiet --example cargo_check_report -- "$capture" || exit 1
exit "$status"
