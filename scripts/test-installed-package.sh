#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
/usr/bin/ktask-mk4 --version
/usr/bin/ktask-mk4 --help
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT
export KTASK_MK4_HOME="$state/home"
git init --quiet --initial-branch=main "$state/project"
git -C "$state/project" -c user.name="Package Test" -c user.email="package-test@example.invalid" commit --quiet --allow-empty -m "Initial commit"
/usr/bin/ktask-mk4 init "$state/project" --name package-smoke --deliver local --full true
/usr/bin/ktask-mk4 projects | grep -F package-smoke
test -d "$KTASK_MK4_HOME/projects"
