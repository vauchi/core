# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/ble_advertisement.spthy.
# Sourced by ci/formal-verification.sh.

tamarin_expect "vauchi-core/verification/ble_advertisement.spthy" verified "" \
    executable scanner_connects_to_the_displayer_it_scanned
tamarin_expect "vauchi-core/verification/ble_advertisement.spthy" falsified "-DNO_SCAN_BINDING" \
    scanner_connects_to_the_displayer_it_scanned
tamarin_diff_expect "vauchi-core/verification/ble_advertisement.spthy" verified "-DUNLINKABILITY"
tamarin_diff_expect "vauchi-core/verification/ble_advertisement.spthy" falsified "-DUNLINKABILITY -DKEY_DERIVED_TOKEN"
