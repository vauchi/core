# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/device_sync.spthy.
# Sourced by ci/formal-verification.sh.

# Candidate forward-secret device sync (#1090, SC-75): an acknowledged batch
# survives a later seed leak, a retained one does not, and static keys fail.
tamarin_expect "vauchi-core/verification/device_sync.spthy" verified "" \
    seed_needs_a_reveal prekey_needs_a_reveal ephemeral_needs_a_reveal \
    executable acked_batch_survives_a_later_seed_leak \
    batch_stays_secret_with_no_reveal seed_holder_reads_what_is_still_retained
tamarin_expect "vauchi-core/verification/device_sync.spthy" falsified "-DSTATIC_ONLY" \
    acked_batch_survives_a_later_seed_leak
