#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The hosts' reset for a profile the notice rollback guard refuses is built
# only with the dev-only notice-core feature (vauchi/private#1492), so one
# platform and one cabi test archive must build it: test:dev-logging runs
# both. They are built in build:tests, which must run in no tag pipeline,
# as notice-core implies dev-build and a tag build refuses that
# (private#794).
#
# Run with no argument, it checks .gitlab-ci.yml and that each fixture in
# ci/tests/fixtures/notice-core-hosts/ fails for the reason its case
# names. `--check <ci-config>` checks one file.
#
# Usage: ci/tests/notice-core-hosts.test.sh [--check ci-config]
#        (from the core repo root)

set -eu
fixtures=ci/tests/fixtures/notice-core-hosts

check() { # ci-config
    config=$1
    failed=0
    expect() {
        if grep -q -e "$1" "$config"; then
            echo "ok: $2"
        else
            echo "FAIL: $2"
            failed=1
        fi
    }

    expect 'archive -p vauchi-cabi --features vauchi-cabi/dev-logging,vauchi-cabi/notice-core ' \
        'the cabi dev-logging archive builds notice-core'
    expect 'archive -p vauchi-platform --features vauchi-platform/dev-logging,vauchi-platform/notice-core ' \
        'the platform dev-logging archive builds notice-core'

    # The rules block of build:tests: from its `rules:` to its next key.
    rules=$(awk '
        /^build:tests:/ { job = 1; next }
        job && /^[^ #]/ { exit }
        job && /^  rules:/ { inside = 1; next }
        job && inside && /^  [a-z_]+:/ { exit }
        job && inside { print }
    ' "$config")
    if [ -z "$rules" ]; then
        echo "FAIL: build:tests has no rules"
        failed=1
    elif printf '%s\n' "$rules" | grep -q 'CI_COMMIT_TAG'; then
        echo "FAIL: build:tests may run in a tag pipeline"
        failed=1
    else
        echo "ok: build:tests runs in no tag pipeline"
    fi
    return "$failed"
}

if [ "${1:-}" = "--check" ]; then
    check "${2:?a CI config to check}"
    exit $?
fi

status=0
if check .gitlab-ci.yml; then
    echo "=== .gitlab-ci.yml: pass"
else
    echo "FAIL: .gitlab-ci.yml does not hold what the hosts' reset tests need"
    status=1
fi

# Each fixture must fail, with the line its case names.
caught() { # fixture, expected FAIL line
    if out=$(check "$fixtures/$1.yml"); then
        echo "FAIL: $1.yml passed; the check cannot see what it guards"
        status=1
    elif printf '%s\n' "$out" | grep -q -F -x -e "$2"; then
        echo "ok: $1.yml is caught: $2"
    else
        echo "FAIL: $1.yml failed without '$2':"
        printf '%s\n' "$out"
        status=1
    fi
}

caught commented-archives 'FAIL: the cabi dev-logging archive builds notice-core'
caught commented-archives 'FAIL: the platform dev-logging archive builds notice-core'
caught tag-reference 'FAIL: build:tests may run in a tag pipeline'
caught outside-reference 'FAIL: build:tests rules cannot be verified: .from-an-include is not in this file'
caught inherited-rules 'FAIL: build:tests rules cannot be verified: it has none of its own'
caught rule-without-if 'FAIL: build:tests may run in a tag pipeline'

exit "$status"
