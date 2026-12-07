# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/device_signing.spthy.
# Sourced by ci/formal-verification.sh.

# Per-device signing (#970, SC-62): a seed holder cannot sign as a pinned device,
# and can still mint a new one. Each flag reintroduces a hole found in review.
tamarin_expect "vauchi-core/verification/device_signing.spthy" verified "" \
    seed_needs_a_reveal device_key_needs_a_reveal executable \
    a_pinned_key_never_changes a_seed_holder_cannot_sign_as_a_pinned_device \
    only_a_named_key_is_ever_pinned a_seed_holder_can_mint_a_new_device
tamarin_expect "vauchi-core/verification/device_signing.spthy" falsified "-DFORGET_PIN" \
    a_pinned_key_never_changes a_seed_holder_cannot_sign_as_a_pinned_device
tamarin_expect "vauchi-core/verification/device_signing.spthy" falsified "-DNO_PRESENCE" \
    only_a_named_key_is_ever_pinned
