#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# e2e's TUI journeys against a Core merge request's own commit
# (vauchi/private#1297, ADR-082 item 3). The smoke suite's Core device runs
# no app engine; `vauchi-tui` does. With the sync call removed from the
# engine, the smoke suite and e2e's 279 CLI tests passed and these journeys
# did not. e2e's own job builds the TUI on the Core tag tui pins, so it sees
# a Core change only after a release and a pin bump; this one builds it on
# the merge request's Core.
#
# A failure is attributed as in ci/e2e-smoke.sh (vauchi/private#1034): if
# the journeys fail on the MR's Core they are tried on the target branch's.
# When the target fails too, tui or e2e is behind Core, not this MR's
# doing: exit 3, which the job allows as a warning.
#
# Each attempt aligns its job-private consumer, tagged TUI renderer and
# hardware shell with that Core's contract. Otherwise a contract move cannot compile
# the journeys and also hides candidate-only regressions (#773). The TUI also
# takes that Core's cohort runtime (notice-core) when the Core defines it: a
# Core with cohorts refuses to sync without it (private#1375).
#
# The relays the journeys run against stay at e2e's pins and do not depend
# on this Core, so E2E_PINNED_BIN_CACHE keeps them between jobs: building
# them cold was most of this job's first ten minutes. Each job works on its
# own copy; e2e's build script reuses a binary only at the commit and build
# profile its markers name, and the cache is replaced whole when one moved.
#
# Usage: ci/e2e-tui-journey.sh <e2e-checkout> <mr-core-dir> <target-core-dir>
# Env:   E2E_PINNED_BIN_CACHE  a directory on the runner kept between jobs
# Exit:  0 the MR passes; 1 only the MR fails; 3 the target fails too.

set -eu
script_dir=$(CDPATH='' cd "$(dirname "$0")" && pwd)

e2e=${1:?usage: e2e-tui-journey.sh <e2e-checkout> <mr-core-dir> <target-core-dir>}
mr_core=${2:?mr core dir}
target_core=${3:?target core dir}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Temporarily omit `integration_tui_to_tui_device_link` and
# `integration_tui_to_tui_link_exchange` until `vauchi/e2e` updates its TUI
# driver for ADR-089 (vauchi/private#1664): `TuiDevice::create_identity` stops
# before the 24-word paper-root / 3-guardian ceremony completes, and new
# identities show "Authorize a device" instead of `vauchi://device-link?`.
journeys='test(/cross_platform::test_tui_create_identity/) + test(/cross_platform::test_tui_list_contacts_when_contacts_are_already_visible/)'

cache=${E2E_PINNED_BIN_CACHE:-}
bin="$work/bin"
mkdir -p "$bin"
# A copy that fails half way (another job replacing the cache) is dropped:
# a marker beside a truncated binary would pass the build script's check.
if [ -n "$cache" ] && [ -d "$cache" ] && ! cp -R "$cache/." "$bin/"; then
    rm -rf "$bin"
    mkdir -p "$bin"
fi
markers() { cat "$1"/*.sha "$1"/*.build-profile 2>/dev/null || true; }
restored=$(markers "$bin")

# Not safe for two writers: if two jobs finish together, one mv lands its
# copy inside the directory the other just moved into place. It relies on
# test:e2e-tui-journey holding the e2e-tree-<kind> resource group, and on
# the car-only rule leaving merge_train the one kind that runs it
# (vauchi/private#1467).
save_cache() {
    [ -n "$cache" ] || return 0
    [ -n "$(markers "$bin")" ] && [ "$(markers "$bin")" != "$restored" ] || return 0
    mkdir -p "$(dirname "$cache")"
    rm -rf "$cache.new.$$"
    cp -R "$bin" "$cache.new.$$"
    rm -rf "$cache"
    mv "$cache.new.$$" "$cache"
    restored=$(markers "$bin")
}

journeys_against() { # core-dir name
    copy="$work/$2"
    cp -R "$e2e" "$copy"
    cp "$copy/ci/point-core-at.sh" "$copy/ci/point-core-original.sh"
    cp "$script_dir/point-tui-cohort.py" "$copy/ci/point-tui-cohort.py"
    cp "$script_dir/../scripts/align-contract-pins.py" "$copy/ci/align-contract-pins.py"
    # The same entry point is called for the Linux app cloned by e2e later.
    cat > "$copy/ci/point-core-at.sh" <<'POINT'
#!/bin/sh
set -eu
here=$(CDPATH='' cd "$(dirname "$0")" && pwd)
sh "$here/point-core-original.sh" "$@"
python3 "$here/point-tui-cohort.py" "$@"
POINT
    rc=0
    sh "$copy/ci/point-core-at.sh" "$1" "$copy/Cargo.toml" &&
        (cd "$copy" && E2E_CORE_DIR="$1" E2E_BIN_DIR="$bin" sh ci/tui-journey.sh "$work/$2-job" -E "$journeys") ||
        rc=$?
    save_cache
    return "$rc"
}

if journeys_against "$mr_core" mr; then
    echo "the TUI journeys pass against this merge request's Core"
    exit 0
fi
echo "the TUI journeys failed against this merge request's Core; trying the target branch's Core"
if journeys_against "$target_core" target; then
    echo "FAIL: the TUI journeys pass against the target branch and fail against this merge request" >&2
    exit 1
fi
echo "WARN: the TUI journeys fail against the target branch's Core too: tui or e2e is behind Core." >&2
echo "      Not this merge request's doing; land their Core bump." >&2
exit 3
