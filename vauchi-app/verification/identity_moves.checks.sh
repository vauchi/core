# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/identity_moves.qnt.
# Sourced by ci/formal-verification.sh.

# The chain of moves and the chain exchange as the proposed text states
# them (private#1098, #1392): the eight rows of In-Person Exchange E12, a
# lost last frame and a failed save healed by the next exchange, a
# sibling's item and its replay, the chain bound, the stated limits as
# reachable witnesses, and four findings: a contact two moves behind
# follows a thief who holds the key it waits for; a chain that returns to
# its start leaves a contact under a key the same plan retired; an entry
# pinned on an applied key's commitment is never moved; a sibling that met
# the owner first drops its sibling's later item and keeps an older key.
quint_trace identity_moves.qnt as_specified '(row[0-9]|heal|bound|sibling|limit|attacker|finding)_'
# Every invariant the text keeps, sampled (not exhaustive), and the
# witnesses that show the samples reach the states those invariants
# speak of.
quint_expect identity_moves.qnt as_specified ok run text_invariants
quint_expect identity_moves.qnt as_specified violation run witness_two_missed_moves_caught_up
quint_expect identity_moves.qnt as_specified violation run witness_past_the_bound
quint_expect identity_moves.qnt as_specified violation run witness_one_side_finalized
quint_expect identity_moves.qnt as_specified violation run witness_chain_exchange_refused
# Sentinels: each bent rule reaches a state its invariant forbids, by an
# explicit trace and by the sampler.
quint_trace identity_moves.qnt skip_retired_check sentinel_retired
quint_expect identity_moves.qnt skip_retired_check violation run retired_key_never_accepted_again
quint_trace identity_moves.qnt second_successor sentinel_second
quint_expect identity_moves.qnt second_successor violation run one_successor_per_revealed_key
quint_trace identity_moves.qnt broadcast_replaces sentinel_broadcast
quint_expect identity_moves.qnt broadcast_replaces violation run commitment_changes_only_by_a_move
quint_trace identity_moves.qnt finalize_alone sentinel_finalize
quint_expect identity_moves.qnt finalize_alone violation run stores_agree_after_a_chain_exchange
quint_trace identity_moves.qnt partial_plan sentinel_write_plan
quint_expect identity_moves.qnt partial_plan violation run refused_exchange_changes_nothing
quint_trace identity_moves.qnt one_move_only sentinel_one_move
quint_expect identity_moves.qnt one_move_only violation run catch_up_in_one_exchange
