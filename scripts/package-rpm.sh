#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

usage() {
    echo "Usage: $0 [--srpm|--rpm] [output-directory]" >&2
    exit 2
}
mode=${1:---rpm}
[[ "$mode" == --srpm || "$mode" == --rpm ]] || usage
[[ $# -le 2 ]] || usage
outdir=${2:-target/packages}
mkdir -p "$outdir"
outdir=$(realpath "$outdir")

# Derive the source archive, spec and version from the exact same Git commit.
revision=$(git rev-parse HEAD)
version=$(git show "$revision:Cargo.toml" | python3 -c 'import sys,tomllib; print(tomllib.loads(sys.stdin.read())["package"]["version"])')
name=ktask-mk4
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/rpmbuild"
git show "$revision:packaging/$name.spec.in" | sed "s/@VERSION@/$version/g" > "$work/$name.spec"
git archive --format=tar.gz --prefix="$name-$version/" --output="$work/$name-$version.tar.gz" "$revision"

args=(--define "_topdir $work/rpmbuild" --define "_sourcedir $work" --define "_srcrpmdir $outdir" --define "_rpmdir $outdir")
if [[ "$mode" == --srpm ]]; then
    rpmbuild -bs "$work/$name.spec" "${args[@]}"
else
    rpmbuild -ba "$work/$name.spec" "${args[@]}"
fi
