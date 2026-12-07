# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/link_exchange.spthy.
# Sourced by ci/formal-verification.sh.

tamarin_expect "vauchi-core/verification/link_exchange.spthy" verified "" \
    executable contact_only_after_approval
tamarin_expect "vauchi-core/verification/link_exchange.spthy" falsified "-DFIRST_OPENER" \
    contact_only_after_approval
tamarin_expect "vauchi-core/verification/link_exchange.spthy" falsified "-DPIN_CONFIRMED" \
    contact_only_after_approval
tamarin_expect "vauchi-core/verification/link_exchange.spthy" falsified "-DCODE_IN_LINK" \
    contact_only_after_approval
