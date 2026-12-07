# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/guardian_succession.qnt.
# Sourced by ci/formal-verification.sh.

# The one successor of an identity or policy (private#796, P11, P19):
# one-per-group sign-once forks, a split sign-once stalls, ballots carry a
# certified value into a retry, a rolled-back device forks P1's majority
# but not P19's quorum (that trace shows one promise set, not all).
quint_trace guardian_succession.qnt naive naive_
quint_trace guardian_succession.qnt sign_once sign_once_
quint_trace guardian_succession.qnt ballots ballots_
quint_trace guardian_succession.qnt ballots_rolled_back rolled_back_
quint_trace guardian_succession.qnt tolerant_rolled_back tolerant_
