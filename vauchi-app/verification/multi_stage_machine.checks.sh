# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/multi_stage_machine.qnt (extended set).
# Sourced by ci/formal-verification.sh.

# A multi-stage phase never outlives its budget; random simulation cannot
# draw the 13 silent ticks the sentinel needs, so both run under Apalache.
quint_expect multi_stage_machine.qnt main_today ok verify no_phase_outlives_its_budget
quint_expect multi_stage_machine.qnt no_step_timeout violation verify no_phase_outlives_its_budget
