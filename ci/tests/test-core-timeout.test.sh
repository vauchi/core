#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later

set -eu

ROOT=$(CDPATH='' cd -- "$(dirname "$0")/../.." && pwd)
PIPELINE="$ROOT/.gitlab-ci.yml"

job=$(
    awk '
        /^test:core:/ { capture = 1 }
        /^test:vectors:/ { capture = 0 }
        capture { print }
    ' "$PIPELINE"
)

if ! printf '%s\n' "$job" | grep -Fq '.timeout-long'; then
    echo "FAIL: test:core runs the full core integration archive and must extend .timeout-long" >&2
    exit 1
fi

echo "PASS: test:core extends .timeout-long"
