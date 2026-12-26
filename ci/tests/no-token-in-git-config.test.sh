#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Long-lived bot/push tokens must never be written into .git/config via
# `git remote set-url` on persistent shell runners (vauchi/private#807).

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
failures=0

fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

# 1. No CI file may embed PROJECT_ACCESS_TOKEN or CI_PUSH_TOKEN* in git remote set-url.
for f in "$ROOT/.gitlab-ci.yml" "$ROOT"/ci/*.yml; do
    [ -f "$f" ] || continue
    if grep -nE 'git[[:space:]]+remote[[:space:]]+set-url.*\$\{?(PROJECT_ACCESS_TOKEN|CI_PUSH_TOKEN[A-Z0-9_]*)\}?' "$f"; then
        fail "$f writes a long-lived token into .git/config via git remote set-url"
    fi
done

# 2. auto-tag:version must authenticate via GIT_ASKPASS + credential-free URL.
AUTO_TAG="$ROOT/ci/auto-tag-and-dev-rc.yml"
if ! grep -q 'GIT_ASKPASS' "$AUTO_TAG"; then
    fail "ci/auto-tag-and-dev-rc.yml must use GIT_ASKPASS for bot pushes"
fi
if ! grep -q 'credential\.helper ""' "$AUTO_TAG"; then
    fail "ci/auto-tag-and-dev-rc.yml must clear local credential.helper before GIT_ASKPASS"
fi

if [ "$failures" -ne 0 ]; then
    echo "$failures failure(s)" >&2
    exit 1
fi
echo "PASS: no long-lived token persisted via git remote set-url"
