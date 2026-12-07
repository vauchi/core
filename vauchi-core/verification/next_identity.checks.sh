# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/next_identity.spthy.
# Sourced by ci/formal-verification.sh.

# The next identity registered in advance (#796, P25): its seed stays
# secret with the old phone stolen unless a P19 quorum of policy guardians,
# the sealed paper with the password, or the new phone leaks.
tamarin_expect "vauchi-core/verification/next_identity.spthy" verified "" \
    executable next_seed_secrecy
tamarin_expect "vauchi-core/verification/next_identity.spthy" falsified "-DMAJORITY" next_seed_secrecy
tamarin_expect "vauchi-core/verification/next_identity.spthy" falsified "-DPAPER_UNSEALED" next_seed_secrecy
tamarin_expect "vauchi-core/verification/next_identity.spthy" falsified "-DPIECES_ON_PHONE" next_seed_secrecy
