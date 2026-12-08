# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/device_link.spthy.
# Sourced by ci/formal-verification.sh.

tamarin_expect "vauchi-core/verification/device_link.spthy" verified "" \
    executable refuse_executable two_parts_executable seed_secrecy part_secrecy \
    initiator_agreement joiner_agreement acknowledgement_origin refusal_origin \
    qr_leak_exposes_seed qr_leak_lets_attacker_choose_joiner_identity
# Without the channel key, snapshot parts leak to the relay.
tamarin_expect "vauchi-core/verification/device_link.spthy" falsified "-DPARTS_IN_CLEAR" \
    part_secrecy
# Without signing Ack with ~dk, a compromised relay with a leaked QR forges Ack.
tamarin_expect "vauchi-core/verification/device_link.spthy" falsified "-DNO_ACK_SIG" \
    acknowledgement_origin
# Without signing Refuse with ~dk, a compromised relay with a leaked QR forges Refuse.
tamarin_expect "vauchi-core/verification/device_link.spthy" falsified "-DNO_REFUSE_SIG" \
    refusal_origin
tamarin_expect "vauchi-core/verification/device_link.spthy" verified "-DHONEST_RELAY" \
    executable refuse_executable two_parts_executable seed_secrecy part_secrecy \
    initiator_agreement joiner_agreement acknowledgement_origin refusal_origin \
    photographed_qr_alone_keeps_the_seed
# Without the code comparison the attacker's own request gets the seed.
tamarin_expect "vauchi-core/verification/device_link.spthy" falsified "-DHONEST_RELAY -DNO_CODE_CHECK" \
    photographed_qr_alone_keeps_the_seed
