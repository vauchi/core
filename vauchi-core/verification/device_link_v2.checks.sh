# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/device_link_v2.spthy.
# Sourced by ci/formal-verification.sh.

# Candidate v2 (#788): every QR copied, the relay hostile, the code ground.
tamarin_expect "vauchi-core/verification/device_link_v2.spthy" verified "" \
    executable seed_secrecy initiator_agreement joiner_agreement
# Without the commitment the attacker grinds its nonce to match the code.
tamarin_expect "vauchi-core/verification/device_link_v2.spthy" falsified "-DNO_COMMITMENT" \
    seed_secrecy initiator_agreement
# Without DH the link key alone decrypts the seed.
tamarin_expect "vauchi-core/verification/device_link_v2.spthy" falsified "-DNO_DH" \
    seed_secrecy joiner_agreement
# Grinding is that attack: without it the no-commitment design holds.
tamarin_expect "vauchi-core/verification/device_link_v2.spthy" verified "-DNO_COMMITMENT -DNO_GRIND" \
    seed_secrecy initiator_agreement joiner_agreement
