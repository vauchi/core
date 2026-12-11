#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/journey-fixture-tests.sh with one run that names no tests: the job
# would run vauchi-app's whole suite from test:app's archive a second time.
# Read as text by notice-core-hosts.test.sh, never run.

archive=${JOURNEY_FIXTURE_ARCHIVE:-$HOME/.cache/vauchi-ci/archives/core/none/app.tar.zst}
run() {
    cargo nextest run --profile ci --archive-file "$archive" "$@"
}

run -E 'binary(screen_catalog_fixture_tests)'
run --no-fail-fast
