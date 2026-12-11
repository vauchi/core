#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The quint that formal-lane.test.sh and formal-changed-only.test.sh put in
# place of the real one, so both run the same stub and no prover starts.
#
# `run` and `verify` print both verdicts, so every quint_expect is met.
# `test` prints a line, in quint's own format, for each `run` of the model
# that --match selects: a trace passes; a sentinel_ trace passes and fails,
# since its verdict depends on the instance, so a check of which sentinels
# pass where must count them by name. A selection that matches no `run`
# prints nothing, as quint prints no passing test.
#
# STUB_QUINT_VERSION   the version `--version` answers (required)
# STUB_QUINT_LOG       file each call's arguments are appended to
# STUB_QUINT_ONLY_PASSES, STUB_QUINT_ONLY_FAILS
#                      a trace that gets only that verdict

case "${1:-}" in
    --version)
        echo "${STUB_QUINT_VERSION:?the self-test sets STUB_QUINT_VERSION}"
        exit 0
        ;;
esac
[ -n "${STUB_QUINT_LOG:-}" ] && printf '%s\n' "$*" >> "$STUB_QUINT_LOG"
if [ "${1:-}" != test ]; then
    echo "[ok]"
    echo "[violation]"
    exit 0
fi
main=""
match=""
model=""
for arg in "$@"; do
    case "$arg" in
        --main=*) main=${arg#--main=} ;;
        --match=*) match=${arg#--match=} ;;
        *.qnt) model=$arg ;;
    esac
done
failed=0
sed -n 's/^  run \([A-Za-z0-9_]*\) *=.*/\1/p' "$model" | grep -E -- "$match" | while IFS= read -r name; do
    if [ "$name" != "${STUB_QUINT_ONLY_FAILS:-}" ]; then
        echo "    ok $main::stub::$name passed 1 test(s)"
    fi
    case "$name" in
        sentinel_*)
            if [ "$name" != "${STUB_QUINT_ONLY_PASSES:-}" ]; then
                failed=$((failed + 1))
                echo "    $failed) $main::stub::$name failed after 1 test(s)"
            fi
            ;;
    esac
done
