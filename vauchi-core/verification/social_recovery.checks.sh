# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/social_recovery.spthy.
# Sourced by ci/formal-verification.sh.

# Social recovery, then rekeying online with every old contact (#796):
# the guardian backup gives Alice each contact's identity key, so both
# sides authenticate although the thief holds the shared keys.
tamarin_expect "vauchi-core/verification/social_recovery.spthy" verified "" \
    executable backup_needs_both_guardians john_rekeys_only_with_the_real_alice \
    alice_rekeys_only_with_the_real_john new_key_secrecy
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DNO_PROOF_CHECK" \
    john_rekeys_only_with_the_real_alice
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DNO_ANSWER_SIGNATURE" \
    alice_rekeys_only_with_the_real_john
tamarin_expect "vauchi-core/verification/social_recovery.spthy" verified "-DGROUP_OF_TWO" \
    backup_needs_both_guardians a_group_mate_can_stand_in
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DGROUP_OF_TWO -DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "vauchi-core/verification/social_recovery.spthy" verified "-DTHREE_GROUPS" \
    executable backup_needs_both_guardians a_group_mate_can_stand_in
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DTHREE_GROUPS -DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "vauchi-core/verification/social_recovery.spthy" falsified "-DUNBOUND_ANSWER" \
    alice_rekeys_only_with_the_real_john
