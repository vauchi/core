# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/own_device_directions.spthy.
# Sourced by ci/formal-verification.sh.

# Own-device directions with rule E and signed refreshes (private#1486,
# SC-75), one lemma per run: an item of epoch 1 survives a later seed leak,
# one of the seed epoch does not, and only the seed opens it. Rule E as a
# latch writes in the seed epoch after a late refresh moves the sender
# back (its seed-only run is left out: no verdict at 6.8 GB). Unsigned, a
# seed holder on the network becomes both ends of epoch 1.
own=vauchi-core/verification/own_device_directions.spthy
for f in "" "-DUNSIGNED_REFRESH"; do
    for l in executable_confirmed_in_the_new_epoch \
        executable_confirmed_in_the_seed_epoch \
        a_late_refresh_moves_the_sender_back item_survives_a_later_seed_leak; do
        tamarin_wellformed_lemma_expect "$own" "$l" verified "$f"
    done
    tamarin_wellformed_lemma_expect "$own" item_survives_a_later_seed_leak falsified \
        "${f:+$f }-DEPOCH0_ITEMS"
    tamarin_wellformed_lemma_expect "$own" an_item_of_the_seed_epoch_needs_the_seed verified \
        "${f:+$f }-DEPOCH0_ITEMS"
done
tamarin_wellformed_lemma_expect "$own" no_real_item_in_the_seed_epoch_after_a_move_back verified ""
tamarin_wellformed_lemma_expect "$own" item_survives_a_later_seed_leak falsified "-DRULE_E_LATCH"
tamarin_wellformed_lemma_expect "$own" no_real_item_in_the_seed_epoch_after_a_move_back \
    falsified "-DRULE_E_LATCH"
for l in sender_agrees_with_its_receiver_before_a_real_item \
    receiver_moves_only_into_an_epoch_its_sender_opened \
    item_stays_secret_from_an_active_seed_holder \
    sender_follows_only_its_receivers_refreshes; do
    tamarin_wellformed_lemma_expect "$own" "$l" verified ""
    tamarin_wellformed_lemma_expect "$own" "$l" falsified "-DUNSIGNED_REFRESH"
done
