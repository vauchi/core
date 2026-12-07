# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/mailbox_token.spthy.
# Sourced by ci/formal-verification.sh.

tamarin_diff_expect "vauchi-core/verification/mailbox_token.spthy" verified ""
tamarin_diff_expect "vauchi-core/verification/mailbox_token.spthy" falsified "-DSTABLE_TOKEN"
