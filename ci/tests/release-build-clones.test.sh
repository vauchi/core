#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Contract test for vauchi/private#807 step 2 follow-up:
# Since stable and RC tags now build Apple and Android bindings from source
# (fetch-or-build-bindings.sh), build:apple and build:android must clone
# sibling locales and themes repos so vauchi-app/build.rs does not silently
# fall back to an empty themes.json catalog.

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
BUILD_YML="$ROOT/ci/build.yml"

fails=0
fail() {
    echo "FAIL: $1" >&2
    fails=$((fails + 1))
}

job_block() {
    awk -v job="$1:" '
        $0 == job { in_job = 1; next }
        in_job && /^[^[:space:]#]/ { exit }
        in_job { print }
    ' "$BUILD_YML"
}

apple_block=$(job_block "build:apple")
android_block=$(job_block "build:android")

for ref in '.clone-locales' '.clone-themes'; do
    if ! printf '%s\n' "$apple_block" | grep -Ev '^[[:space:]]*#' | grep -Fq "$ref"; then
        fail "build:apple missing $ref in before_script"
    fi
    if ! printf '%s\n' "$android_block" | grep -Ev '^[[:space:]]*#' | grep -Fq "$ref"; then
        fail "build:android missing $ref in before_script"
    fi
done

if [ "$fails" -ne 0 ]; then
    echo "$fails failure(s)" >&2
    exit 1
fi
echo "PASS: build:apple and build:android clone locales and themes before building from source"
