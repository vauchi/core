# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/guardian_history.qnt.
# Sourced by ci/formal-verification.sh.

# Chained decisions: a recovery competes with a policy change, the next
# decision goes to the new guardians, a lost phone is recovered again;
# deleting retired keys closes the old decision, stolen undeleted ones
# fork a contact offline since the handover (P23's accepted exposure).
quint_trace guardian_history.qnt deleted_keys '(history|deleted)_'
quint_trace guardian_history.qnt stolen_old_keys '(history|stolen)_'
