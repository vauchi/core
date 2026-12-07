# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/duress_cover.spthy.
# Sourced by ci/formal-verification.sh.

# Duress cover (#811, ADR-032): a coercer watching the wire cannot tell a
# duress unlock that sends cover from a normal unlock that sends their
# edit — unless they also extract the ratchet keys, the design's limit.
tamarin_diff_expect "vauchi-core/verification/duress_cover.spthy" verified ""
tamarin_diff_expect "vauchi-core/verification/duress_cover.spthy" falsified "-DCOERCER_HOLDS_RATCHET"
