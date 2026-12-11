# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-app/verification/identity_moves.qnt.
# Sourced by ci/formal-verification.sh, once in each set the model is in.

# Every invariant the text keeps, sampled (not exhaustive). The sampler
# took 686 s of the models job's hour (job 18877170050), so it runs in the
# extended set, nightly; most traces below assert them in the state they
# end in.
if [ "${checks_set:?set by ci/formal-verification.sh}" = extended ]; then
    quint_expect identity_moves.qnt as_specified ok run text_invariants
    return 0
fi

# The chain of moves and the chain exchange as the proposed text states
# them (private#1098, #1392): the eight rows of In-Person Exchange E12, a
# lost last frame and a failed save healed by the next exchange, a
# sibling's items in both orders of arrival, the chain bound, the stated
# limits as reachable witnesses (a contact two or more moves behind
# follows a thief who holds the key it waits for, until the person removes
# it and exchanges again; a commitment copied after the move stays where
# it is), the two-successors refusal and who can cause it, and a chain
# that returns to a key it retired, refused.
# One selection per row and per group: quint_trace fails a selection that
# matches no trace, so a renamed row or group fails here instead of
# dropping out of a wider pattern.
for im_group in row1 row2 row3 row4 row5 row6 row7 row8 heal bound sibling limit attacker removal plain; do
    quint_trace identity_moves.qnt as_specified "${im_group}_"
done
# The witnesses that show the sampler, with the seed text_invariants uses,
# reaches the states those invariants speak of, and the stated limit of a
# contact two or more moves behind, reached.
quint_expect identity_moves.qnt as_specified violation run witness_two_missed_moves_caught_up
quint_expect identity_moves.qnt as_specified violation run witness_past_the_bound
quint_expect identity_moves.qnt as_specified violation run witness_one_side_finalized
quint_expect identity_moves.qnt as_specified violation run witness_chain_exchange_refused
quint_expect identity_moves.qnt as_specified violation run witness_two_successors_refused
quint_expect identity_moves.qnt as_specified violation run witness_siblings_synced_on_a_moved_owner
quint_expect identity_moves.qnt as_specified violation run no_contact_follows_a_forged_move
# identity_moves_sentinels <main> <prefix|none>: of all the sentinel
# traces, the instance's own (named by prefix) pass and every other fails;
# in as_specified (none) all fail. So each sentinel trace needs its own
# bent rule, and a second rule bent in an instance shows here. quint
# reports each trace once, passed or failed, so the check counts by name:
# its own passed and the others failed is the whole verdict, and the
# self-tests' stub, which gives a sentinel both, meets it.
identity_moves_sentinels() {
    prover_runs=$((prover_runs + 1))
    im_model=vauchi-app/verification/identity_moves.qnt
    im_all=$(grep -c '^  run sentinel_' "$im_model") || true
    im_mine=$(grep -c "^  run sentinel_$2" "$im_model") || true
    im_others=$((im_all - im_mine))
    im_out=$(HOME=${quint_home:?set by ci/formal-verification.sh} quint test --backend=typescript --main="$1" --match='^sentinel_' "$im_model" 2>&1) || true
    im_own=$(printf '%s\n' "$im_out" | grep -cE "^ +ok .*::sentinel_$2") || true
    im_others_failed=$(printf '%s\n' "$im_out" | grep -E '^ +[0-9]+\) .*::sentinel_.* failed after' |
        grep -cvF "::sentinel_$2") || true
    echo "identity_moves.qnt $1 sentinels: $im_own of its own $im_mine passed; $im_others_failed of the other $im_others failed"
    if [ "$im_own" != "$im_mine" ] || [ "$im_others_failed" != "$im_others" ] ||
        { [ "$2" != none ] && [ "$im_mine" = 0 ]; }; then
        printf '%s\n' "$im_out" | grep -iE '^ +ok |failed after|error' || true
        echo "FAIL: identity_moves.qnt sentinel traces in $1 are not exactly its own" >&2
        exit 1
    fi
}
identity_moves_sentinels as_specified none
# Sentinels: each bent rule reaches a state its invariant forbids, by an
# explicit trace and by the sampler. second_successor by its trace alone:
# since D7 step 3 refuses a landing on a retired key, a second successor
# lands only at a contact whose revocation arrived after it applied the
# move, which seed 7 did not reach in 20000 samples (seeds 3 and 9 reach
# it, one_successor_per_revealed_key violated in about 95 seconds; tried
# on 2026-12-11 on the model at 660d95e2d).
identity_moves_sentinels skip_retired_check retired
quint_expect identity_moves.qnt skip_retired_check violation run retired_key_never_accepted_again
identity_moves_sentinels second_successor second
identity_moves_sentinels broadcast_replaces broadcast
quint_expect identity_moves.qnt broadcast_replaces violation run commitment_changes_only_by_a_move
identity_moves_sentinels finalize_alone finalize
quint_expect identity_moves.qnt finalize_alone violation run stores_agree_after_a_chain_exchange
identity_moves_sentinels partial_plan write_plan
quint_expect identity_moves.qnt partial_plan violation run refused_exchange_changes_nothing
identity_moves_sentinels one_move_only one_move
quint_expect identity_moves.qnt one_move_only violation run catch_up_in_one_exchange
identity_moves_sentinels land_on_retired cycle
quint_expect identity_moves.qnt land_on_retired violation run no_contact_under_a_retired_key
identity_moves_sentinels last_arrival_wins last_arrival
quint_expect identity_moves.qnt last_arrival_wins violation run siblings_agree_on_the_latest_key
identity_moves_sentinels item_ignores_tombstone item_ignores
quint_expect identity_moves.qnt item_ignores_tombstone violation run no_item_revives_a_revoked_contact
