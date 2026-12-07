# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/device_link_machines.qnt.
# Sourced by ci/formal-verification.sh.

quint_expect device_link_machines.qnt reliable_relay ok verify no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt reliable_relay ok verify joiner_seed_implies_registered
# Without the host's expiry check the host registers a device whose
# joiner gave up; a lost response still does, which #808 leaves open.
quint_expect device_link_machines.qnt before_808 violation run no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt lossy_relay violation run no_device_registered_for_a_failed_joiner
