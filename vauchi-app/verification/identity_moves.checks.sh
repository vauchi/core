# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/identity_moves.qnt.
# Sourced by ci/formal-verification.sh.

# The chain of moves and the chain exchange as the proposed text states
# them (private#1098, #1392): the eight rows of In-Person Exchange E12, a
# lost last frame and a failed save healed by the next exchange, a
# sibling's items in both orders of arrival, the chain bound, the stated
# limits as reachable witnesses (a contact two or more moves behind
# follows a thief who holds the key it waits for, until the person removes
# it and exchanges again; a commitment copied after the move stays where
# it is), the two-successors refusal and who can cause it, and a chain
# that returns to a key it retired, refused.
quint_trace identity_moves.qnt as_specified '(row[0-9]|heal|bound|sibling|limit|attacker)_'
# Every invariant the text keeps, sampled (not exhaustive), the witnesses
# that show the samples reach the states those invariants speak of, and
# the stated limit of a contact two or more moves behind, reached.
quint_expect identity_moves.qnt as_specified ok run text_invariants
quint_expect identity_moves.qnt as_specified violation run witness_two_missed_moves_caught_up
quint_expect identity_moves.qnt as_specified violation run witness_past_the_bound
quint_expect identity_moves.qnt as_specified violation run witness_one_side_finalized
quint_expect identity_moves.qnt as_specified violation run witness_chain_exchange_refused
quint_expect identity_moves.qnt as_specified violation run witness_two_successors_refused
quint_expect identity_moves.qnt as_specified violation run witness_siblings_synced_on_a_moved_owner
quint_expect identity_moves.qnt as_specified violation run no_contact_follows_a_forged_move
# Sentinels: each bent rule reaches a state its invariant forbids, by an
# explicit trace and by the sampler. second_successor by its trace alone:
# since D7 step 3 refuses a landing on a retired key, a second successor
# lands only at a contact whose revocation arrived after it applied the
# move, which seed 7 does not reach in 20000 samples (seeds 3 and 9 do).
quint_trace identity_moves.qnt skip_retired_check sentinel_retired
quint_expect identity_moves.qnt skip_retired_check violation run retired_key_never_accepted_again
quint_trace identity_moves.qnt second_successor sentinel_second
quint_trace identity_moves.qnt broadcast_replaces sentinel_broadcast
quint_expect identity_moves.qnt broadcast_replaces violation run commitment_changes_only_by_a_move
quint_trace identity_moves.qnt finalize_alone sentinel_finalize
quint_expect identity_moves.qnt finalize_alone violation run stores_agree_after_a_chain_exchange
quint_trace identity_moves.qnt partial_plan sentinel_write_plan
quint_expect identity_moves.qnt partial_plan violation run refused_exchange_changes_nothing
quint_trace identity_moves.qnt one_move_only sentinel_one_move
quint_expect identity_moves.qnt one_move_only violation run catch_up_in_one_exchange
quint_trace identity_moves.qnt land_on_retired sentinel_cycle
quint_expect identity_moves.qnt land_on_retired violation run no_contact_under_a_retired_key
quint_trace identity_moves.qnt last_arrival_wins sentinel_last_arrival
quint_expect identity_moves.qnt last_arrival_wins violation run siblings_agree_on_the_latest_key
