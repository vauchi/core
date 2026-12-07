# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/guardian_voting.qnt.
# Sourced by ci/formal-verification.sh.

# Unbounded in run length for five guardians, three ballots, two values:
# P19 with one forgetful device keeps one value chosen; P1's majority with
# it does not.
quint_expect guardian_voting.qnt crash_only ok inductive inv:one_value_chosen
quint_expect guardian_voting.qnt tolerant ok inductive inv:one_value_chosen
quint_expect guardian_voting.qnt majority_with_a_faulty_device violation inductive inv:one_value_chosen
