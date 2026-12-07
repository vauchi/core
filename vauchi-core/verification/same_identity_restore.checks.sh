# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/same_identity_restore.spthy.
# Sourced by ci/formal-verification.sh.

# Social recovery restoring the same identity (#796, P32): the phone
# adopts only the claimed identity although anyone can seal another
# backup's shares to its recovery key; the backup needs every group.
tamarin_expect "vauchi-core/verification/same_identity_restore.spthy" verified "" \
    executable restore_adopts_only_the_claimed_identity backup_needs_a_share_of_every_group
tamarin_expect "vauchi-core/verification/same_identity_restore.spthy" falsified "-DNO_TARGET_CHECK" \
    restore_adopts_only_the_claimed_identity
