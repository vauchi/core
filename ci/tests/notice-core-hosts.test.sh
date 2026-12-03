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
# Usage: ci/tests/notice-core-hosts.test.sh [ci-config]
#        (from the core repo root)

set -eu
config=${1:-.gitlab-ci.yml}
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

exit "$failed"
