#!/bin/sh
set -eu

# Points this clone's Git hooks at the repository's .githooks directory.
# Idempotent: safe to run again at any time.

if [ ! -f .githooks/pre-commit ] || ! git rev-parse --git-dir >/dev/null 2>&1; then
    printf 'error: run %s from the repository root\n' "$0" >&2
    exit 1
fi

current=$(git config --local --get core.hooksPath || true)
hooks_path=$(CDPATH= cd -- .githooks && pwd)

if [ "$current" = "$hooks_path" ]; then
    printf '%s\n' "core.hooksPath is already set to $hooks_path; nothing changed"
else
    # Absolute, so a `git commit` run from a subdirectory still finds the hooks.
    git config --local core.hooksPath "$hooks_path"
    printf 'set core.hooksPath to %s (was: %s)\n' "$hooks_path" "${current:-unset}"
fi

printf '%s\n' \
    '' \
    'The pre-commit hook now runs on every commit in this clone.' \
    'It rejects staged Cargo.toml/Cargo.lock changes that would make the' \
    'Portal depend on companion source repositories (a tessera/arca/sigil' \
    'git source, a ../ path dependency, or a Tessera internal crate from the' \
    'registry); use the Portal-owned wire projections and runtime contracts' \
    'instead.'
