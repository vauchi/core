# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/ble_exchange_machine.qnt (extended set).
# Sourced by ci/formal-verification.sh.

# The BLE chrome's stall deadline left the handshake machine holding the
# link (private#842): three violations before #843, none now that a failure
# and a Retry cancel the machine.
for q_inv in no_live_machine_behind_a_failed_screen a_retry_starts_from_no_machine \
    a_contact_is_persisted_only_on_a_live_screen; do
    quint_expect ble_exchange_machine.qnt before_843 violation run "$q_inv"
    quint_expect ble_exchange_machine.qnt failure_cancels_the_machine ok verify "$q_inv"
done
