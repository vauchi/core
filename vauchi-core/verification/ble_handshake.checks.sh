# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/ble_handshake.spthy (extended set).
# Sourced by ci/formal-verification.sh.
#
# The six capped runs took 18 minutes on CI (job 17540297472): extended.

tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" executable verified ""
tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" session_key_secrecy verified ""
tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" scanner_binds_the_displayer verified ""
tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" scanner_binds_the_displayer falsified "-DRADIO_ONLY"
tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" displayer_binds_the_scanner falsified ""
tamarin_lemma_expect "vauchi-core/verification/ble_handshake.spthy" displayer_binds_the_scanner falsified "-DQR_PRIVATE"
