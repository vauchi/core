# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/recovery_acceptance.spthy.
# Sourced by ci/formal-verification.sh.

# Recovery acceptance (#796): both rekey designs; the remote one cannot
# authenticate John to Alice, which the exists-trace lemma records.
tamarin_expect "vauchi-core/verification/recovery_acceptance.spthy" verified "" \
    executable accept_needs_the_real_recovery john_key_secrecy \
    a_stranger_can_rekey_with_the_recovering_user
tamarin_expect "vauchi-core/verification/recovery_acceptance.spthy" verified "-DIN_PERSON" \
    executable accept_needs_the_real_recovery john_key_secrecy \
    alice_rekeys_only_with_an_accepting_contact
# Without #797's check the stolen device and one corrupted helper suffice.
tamarin_expect "vauchi-core/verification/recovery_acceptance.spthy" falsified "-DNO_LOST_KEY_CHECK" \
    accept_needs_the_real_recovery
