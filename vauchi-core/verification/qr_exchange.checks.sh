# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/qr_exchange.spthy.
# Sourced by ci/formal-verification.sh.

tamarin_expect "vauchi-core/verification/qr_exchange.spthy" verified "" \
    executable session_key_secrecy no_misbinding
# Without identity binding an attacker re-signs the peer's ephemeral key.
tamarin_expect "vauchi-core/verification/qr_exchange.spthy" falsified "-DNO_IDENTITY_BINDING" \
    no_misbinding
