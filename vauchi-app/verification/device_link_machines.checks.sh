# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/device_link_machines.qnt.
# Sourced by ci/formal-verification.sh.

quint_expect device_link_machines.qnt reliable_relay ok verify no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt reliable_relay ok verify joiner_seed_implies_registered
quint_expect device_link_machines.qnt reliable_relay ok verify adopted_joiner_never_revoked_by_own_refusal
quint_expect device_link_machines.qnt reliable_relay ok verify crash_converges_to_same_list
# Under a lossy relay with crashes and cancellations (Slice 9b), all four
# invariants still hold: an unconfirmed device stays pending, never active.
quint_expect device_link_machines.qnt lossy_relay ok verify no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt lossy_relay ok verify joiner_seed_implies_registered
quint_expect device_link_machines.qnt lossy_relay ok verify adopted_joiner_never_revoked_by_own_refusal
quint_expect device_link_machines.qnt lossy_relay ok verify crash_converges_to_same_list
# Without the host's expiry check and signed Ack protocol (#808 control),
# the host marks a device active whose joiner gave up.
quint_expect device_link_machines.qnt before_808 violation run no_device_registered_for_a_failed_joiner
