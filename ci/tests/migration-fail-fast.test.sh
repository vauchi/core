#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# rust-base.yml cancels a pipeline once one of its jobs fails. A merge
# request that changes the storage, shred or migration code turns that off,
# so a failure on one native platform does not cancel the other's evidence
# (vauchi/private#1178). The dependency manifests were on the same list:
# every merge request touching Cargo.lock lost fail-fast for its whole
# pipeline, and on 2026-12-01 one with a failed blocking job kept its
# oldest-first place in the build lane for over two hours while four others
# waited (vauchi/private#1467). This checks the contract in .gitlab-ci.yml:
#
# - no merge request workflow rule that turns fail-fast off names a
#   dependency manifest;
# - the rule for the migration code still covers every other path that
#   starts the native migration jobs;
# - those jobs still start on a change to either manifest.
#
# YAML is read as GitLab reads it where that changes the answer: a quoted
# path is the path, a trailing comment is not a setting, and `*` stops at a
# `/` where `**` does not.
#
# Usage: ci/tests/migration-fail-fast.test.sh [ci-config] [migration-config]
#        (from the core repo root)

set -eu
# Trigger globs are data here; word-splitting them must not expand them
# against the working tree.
set -f

ci_config="${1:-.gitlab-ci.yml}"
migration_config="${2:-ci/migration-safety.yml}"
job_manifests="Cargo.lock vauchi-core/Cargo.toml"
failures=0

fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

# The paths a block of YAML lists, one per line.
listed_paths() {
    awk '
        /^[[:space:]]*#/ { next }
        {
            line = $0; sub(/[[:space:]]+#.*$/, "", line)
            if (line !~ /^ +- +/) next
            path = line; sub(/^ +- +/, "", path)
            quote = "[\"\047]"; gsub("^" quote "|" quote "$", "", path)
            if (path !~ /[ :]/ && path ~ /[\/.]/) print path
        }'
}

is_manifest() {
    case "$1" in
        Cargo.lock | */Cargo.lock | Cargo.toml | */Cargo.toml) return 0 ;;
    esac
    return 1
}

# Whether one of the globs covers the path. A path that is itself a glob is
# covered only by the same glob: two globs are not compared.
covered() { # path globs
    awk -v file="$1" -v globs="$2" 'BEGIN {
        count = split(globs, glob, " ")
        for (i = 1; i <= count; i++) {
            if (glob[i] == file) exit 0
            if (file ~ /\*/) continue
            re = glob[i]
            gsub(/\./, "[.]", re)
            gsub(/\*\*\//, "@@DIRS@@", re); gsub(/\*\*/, "@@ANY@@", re)
            gsub(/\*/, "[^/]*", re)
            gsub(/@@DIRS@@/, "(.*/)?", re); gsub(/@@ANY@@/, ".*", re)
            if (file ~ ("^" re "$")) exit 0
        }
        exit 1
    }'
}

# Every merge request workflow rule that sets on_job_failure: none, each
# as one line: its paths separated by spaces.
exempt_rules() {
    awk '
        function flush() {
            if (in_rule && is_mr && off) print paths
            in_rule = 0; is_mr = 0; off = 0; paths = ""
        }
        $0 == "workflow:" { in_wf = 1; next }
        in_wf && /^[^[:space:]#]/ { flush(); exit }
        !in_wf || /^[[:space:]]*#/ { next }
        { line = $0; sub(/[[:space:]]+#.*$/, "", line) }
        line ~ /^    - / { flush(); in_rule = 1 }
        in_rule && line ~ /merge_request_event/ { is_mr = 1 }
        in_rule && line ~ /^ +on_job_failure: +none$/ { off = 1 }
        in_rule && line ~ /^ +- +/ {
            path = line; sub(/^ +- +/, "", path)
            quote = "[\"\047]"; gsub("^" quote "|" quote "$", "", path)
            if (path !~ /[ :]/ && path ~ /[\/.]/) paths = paths " " path
        }
        END { flush() }
    ' "$ci_config"
}

rules=$(exempt_rules)
if [ -z "$rules" ]; then
    fail "$ci_config has no merge request workflow rule with on_job_failure: none; this check reads none"
fi

manifest_found=""
migration_rule=""
old_ifs=$IFS
IFS='
'
for rule in $rules; do
    IFS=$old_ifs
    for path in $rule; do
        if is_manifest "$path"; then manifest_found="$manifest_found $path"; fi
        if [ "$path" = "ci/migration-safety.yml" ]; then migration_rule=$rule; fi
    done
    IFS='
'
done
IFS=$old_ifs

if [ -z "$manifest_found" ]; then
    echo "PASS: a dependency manifest alone leaves fail-fast on"
else
    fail "a workflow rule with on_job_failure: none names$manifest_found: any merge request changing a dependency then keeps running, and holding the build lane, after a job of it has failed"
fi

job_paths=$(sed -n '/^\.migration-safety-rules:/,/^[^[:space:].#]/p' "$migration_config" | listed_paths)
if [ -z "$job_paths" ]; then
    fail "$migration_config lists no paths under .migration-safety-rules"
fi
if [ -z "$migration_rule" ]; then
    fail "no workflow rule with on_job_failure: none names ci/migration-safety.yml: a native failure would cancel the other platform's evidence"
fi

uncovered=""
for path in $job_paths; do
    if is_manifest "$path"; then continue; fi
    if ! covered "$path" "$migration_rule"; then uncovered="$uncovered $path"; fi
done
if [ -n "$migration_rule" ] && [ -z "$uncovered" ]; then
    echo "PASS: every migration path that starts the native jobs keeps both platforms' evidence"
elif [ -n "$migration_rule" ]; then
    fail "the native migration jobs start on$uncovered, but the workflow rule does not turn fail-fast off there"
fi

missing=""
for manifest in $job_manifests; do
    found=0
    for path in $job_paths; do
        if [ "$path" = "$manifest" ]; then found=1; fi
    done
    if [ "$found" -eq 0 ]; then missing="$missing $manifest"; fi
done
if [ -z "$missing" ]; then
    echo "PASS: the native migration jobs still start on a change to either manifest"
else
    fail "$migration_config no longer starts the native migration jobs on a change to$missing"
fi

[ "$failures" -eq 0 ]
