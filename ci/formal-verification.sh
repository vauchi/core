#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs Core's formal checks (#757): the Kani parser proofs, the Tamarin
# protocol models and the Quint model of the device-link machines. Each
# model also runs a control that must fail, or a weakened lemma or
# invariant would pass unnoticed.
#
# Usage: [FORMAL_SET=code|models|gate|extended|all] ci/formal-verification.sh
#        (from the core repo root)
# Tools are cached under $FORMAL_HOME (default: ./.formal).
#
# FORMAL_SET picks what runs. `code` checks Rust: the Kani harnesses and
# the wipe tests, about 16 minutes. `models` checks the hand-written
# models, which read no Rust: the Tamarin models and the device-link
# Quint verifies, about 38 minutes with the multi-stage runs beside the
# others (job 18204836658). CI runs each on the merge requests that
# change what it checks (private#1032); `gate`
# is both, the merge-request set before the split. `extended` is
# the rest: the Bluetooth handshake lemmas, one capped prover run each,
# and the Apalache verifies of the Bluetooth and multi-stage machines,
# which together pushed one job past its hour (private#842). `all`, the
# default for a local run, is both.
set -eu

FORMAL_SET=${FORMAL_SET:-all}
case "$FORMAL_SET" in
    code | models | gate | extended | all) ;;
    *)
        echo "FAIL: FORMAL_SET must be code, models, gate, extended or all, not '$FORMAL_SET'" >&2
        exit 2
        ;;
esac
wants() {
    case "$FORMAL_SET" in
        all) return 0 ;;
        gate) [ "$1" = code ] || [ "$1" = models ] ;;
        *) [ "$FORMAL_SET" = "$1" ] ;;
    esac
}

KANI_VERSION=0.68.0
TAMARIN_VERSION=1.12.0
MAUDE_VERSION=3.5.1
FORMAL_HOME=${FORMAL_HOME:-$PWD/.formal}
mkdir -p "$FORMAL_HOME/bin"
PATH="$FORMAL_HOME/bin:$PATH"
export PATH

fetch() { # url dest
    status=$(curl -sL -o "$2" -w '%{http_code}' "$1") || status=000
    [ "$status" = 200 ] || {
        echo "FAIL: $1 → HTTP $status" >&2
        exit 1
    }
}

# ── Kani ──────────────────────────────────────────────────────────────
# Kani compiles with its own nightly rustc; .cargo/config.toml's sccache
# wrapper is not in this image and would not cache that toolchain anyway.
RUSTC_WRAPPER=
export RUSTC_WRAPPER
# Under $FORMAL_HOME, so a CI cache of that one directory keeps both the
# binaries and the toolchain `kani setup` downloads.
KANI_HOME=$FORMAL_HOME/kani
export KANI_HOME
if wants code && ! cargo kani --version 2>/dev/null | grep -q "$KANI_VERSION"; then
    cargo install --locked --root "$FORMAL_HOME" kani-verifier --version "$KANI_VERSION"
    cargo kani setup
fi
if wants code; then
python3 ci/tests/check-kani-result.test.py
mkdir -p .formal-results
padding_report=.formal-results/padding.json
padding_harness=crypto::padding_proofs::unpad_never_panics_and_only_accepts_a_prefixed_plaintext
rm -f "$padding_report"
padding_status=0
cargo kani -p vauchi-core --harness "$padding_harness" --exact \
    -Z unstable-options --export-json "$padding_report" || padding_status=$?
python3 ci/check-kani-result.py "$padding_report" \
    --harness "$padding_harness" --backend-exit "$padding_status" \
    --verifier-version "$KANI_VERSION" \
    --require-cover "maximum modeled input length is reachable" \
    --require-cover "accepted nonempty plaintext is reachable" \
    --require-cover "rejected input is reachable"
# kani_witnessed <harness path> "<kani flags>" <cover description>...: the
# proof holds and every named cover is reached. A proof whose accepting or
# refusing branch became unreachable would otherwise still pass, proving
# nothing about that branch (private#950).
kani_witnessed() {
    k_harness=$1
    k_flags=$2
    shift 2
    k_report=.formal-results/$(printf '%s' "$k_harness" | sed 's/.*:://').json
    rm -f "$k_report"
    k_status=0
    # shellcheck disable=SC2086 # the flags are separate words
    cargo kani -p vauchi-core $k_flags --harness "$k_harness" --exact \
        -Z unstable-options --export-json "$k_report" || k_status=$?
    for k_witness in "$@"; do
        set -- "$@" --require-cover "$k_witness"
        shift
    done
    python3 ci/check-kani-result.py "$k_report" \
        --harness "$k_harness" --backend-exit "$k_status" \
        --verifier-version "$KANI_VERSION" "$@"
}
kani_witnessed exchange::exchange_payload_proofs::parse_exchange_payload_never_panics_and_reads_each_field_at_its_offset "" \
    "an accepted payload is reachable" "a refused payload is reachable"
kani_witnessed exchange::ble::proofs::ble_advertisement_parse_never_panics_and_reads_each_field_at_its_offset "" \
    "an accepted advertisement is reachable" "a refused advertisement is reachable"
kani_witnessed recovery::proofs::recovery_claim_parse_never_panics_and_reads_each_field_at_its_offset "" \
    "an accepted claim is reachable" "a refused claim is reachable"
kani_witnessed recovery::proofs::recovery_time_bounds_are_exact_and_never_overflow "" \
    "an expired claim is reachable" "a claim from the future is reachable" \
    "an expired proof is reachable"
# These stub format! or gf_mul, which CBMC cannot finish within the limits;
# each harness says why its stub keeps the proof meaningful.
kani_witnessed sync::delta_proofs::cek_wrapped_payload_decode_never_panics_and_reads_each_field_at_its_offset "-Z stubbing" \
    "an accepted payload is reachable" "a refused payload is reachable"
kani_witnessed crypto::shamir::proofs::interpolation_never_panics_and_refuses_a_zero_or_repeated_x "-Z stubbing" \
    "an interpolated value is reachable" "a refused zero x is reachable" \
    "a refused repeated x is reachable"
kani_witnessed crypto::shamir::proofs::recover_byte_never_panics "-Z stubbing" \
    "more shares than the buffer holds is reachable" "a recovered byte is reachable"
kani_witnessed crypto::shamir::proofs::reconstruct_refuses_more_shares_than_guardians "-Z stubbing" \
    "a tenth share refused for the count is reachable" \
    "a threshold refused first is reachable"
fi # wants code
# Two recovery parser proofs run by hand, not here: the postcard token
# parser over 140 symbolic bytes verified in 54 minutes on a 24-thread
# laptop and the 171-byte voucher parser had not finished after 40, past
# the 45-minute cap of the extended job as well (private#937, 2026-10-31).
#   cargo kani -p vauchi-core --harness guardian_token_parse_accepts_exactly_one_token
#   cargo kani -p vauchi-core --harness recovery_voucher_parse_accepts_exactly_a_contact_voucher

# ── Wipe on drop: Miri and release (#817) ─────────────────────────────
# Kani cannot model zeroize's barrier; these tests read a dropped value's
# storage back. Miri shows each read is defined behaviour; release shows the
# optimizer keeps the wipe. Kani's own nightly carries Miri too.
if wants code; then
MIRI_TOOLCHAIN=nightly-2026-08-21
rustup toolchain install "$MIRI_TOOLCHAIN" --profile minimal --component miri,rust-src
# The image has neither clang nor mold, the linker .cargo/config.toml names;
# Kani links through its own driver, these cargo runs do not. The linker
# env override takes precedence over the config. The rustflags one does
# not: CARGO_TARGET_*_RUSTFLAGS appends to the config's array, and mold
# stayed (job 17451589766); RUSTFLAGS makes cargo ignore target rustflags.
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
RUSTFLAGS="--cfg rust_analyzer"
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER RUSTFLAGS
for wipe_test in wipe_on_drop_tests heap_wipe_on_drop_tests; do
    cargo +"$MIRI_TOOLCHAIN" miri test -p vauchi-core --no-default-features --features testing \
        --test "$wipe_test"
    cargo test --release -p vauchi-core --features testing --test "$wipe_test"
done
fi # wants code

# ── Tamarin ───────────────────────────────────────────────────────────
if { wants models || wants extended; } && [ ! -x "$FORMAL_HOME/bin/tamarin-prover" ]; then
    scratch=$(mktemp -d)
    fetch "https://github.com/tamarin-prover/tamarin-prover/releases/download/$TAMARIN_VERSION/tamarin-prover-$TAMARIN_VERSION-linux64-ubuntu.tar.gz" "$scratch/tamarin.tar.gz"
    tar -xzf "$scratch/tamarin.tar.gz" -C "$FORMAL_HOME/bin" tamarin-prover
    fetch "https://github.com/maude-lang/Maude/releases/download/Maude$MAUDE_VERSION/Maude-$MAUDE_VERSION-linux-x86_64.zip" "$scratch/maude.zip"
    mkdir -p "$FORMAL_HOME/maude"
    python3 -m zipfile -e "$scratch/maude.zip" "$FORMAL_HOME/maude"
    chmod +x "$FORMAL_HOME/maude/maude"
    printf '#!/bin/sh\nMAUDE_LIB="%s" exec "%s" "$@"\n' \
        "$FORMAL_HOME/maude" "$FORMAL_HOME/maude/maude" > "$FORMAL_HOME/bin/maude"
    chmod +x "$FORMAL_HOME/bin/maude"
    rm -rf "$scratch"
fi

# Tamarin reads files in the locale's encoding; CI images default to C,
# where the model's UTF-8 comments fail to decode.
LC_ALL=C.UTF-8
export LC_ALL
# tamarin_expect <model> <verdict> "<flags>" <lemma>...: every lemma must
# reach <verdict> (verified or falsified) with those -D flags.
tamarin_expect() {
    t_model=$1
    t_verdict=$2
    t_flags=$3
    shift 3
    # shellcheck disable=SC2086 # the flags are separate words
    t_out=$(tamarin-prover --prove $t_flags "$t_model" 2>&1) || {
        printf '%s\n' "$t_out"
        exit 1
    }
    echo "$t_model $t_flags:"
    printf '%s\n' "$t_out" | grep -E '^  [a-z_]+ \((exists|all)-trace' || true
    for t_lemma in "$@"; do
        printf '%s\n' "$t_out" | grep -qE "^  $t_lemma \((exists|all)-traces?\): $t_verdict" || {
            echo "FAIL: Tamarin lemma $t_lemma is not $t_verdict ($t_model $t_flags)" >&2
            exit 1
        }
    done
}

# tamarin_diff_expect <model> <verdict> "<flags>": the model's two sides
# (`diff(...)`) must be observationally equivalent (verified) or
# distinguishable (falsified) with those -D flags.
tamarin_diff_expect() {
    d_model=$1
    d_verdict=$2
    d_flags=$3
    # shellcheck disable=SC2086 # the flags are separate words
    d_out=$(tamarin-prover --prove --diff $d_flags "$d_model" 2>&1) || {
        printf '%s\n' "$d_out"
        exit 1
    }
    echo "$d_model --diff $d_flags:"
    printf '%s\n' "$d_out" | grep -E '^  DiffLemma:' || true
    printf '%s\n' "$d_out" | grep -qE "^  DiffLemma:  Observational_equivalence : $d_verdict" || {
        echo "FAIL: Tamarin observational equivalence is not $d_verdict ($d_model --diff $d_flags)" >&2
        exit 1
    }
}

# One lemma per prover run under a heap cap: ble_handshake.spthy proved
# as a whole exhausts memory (private#842).
tamarin_lemma_expect() {
    l_model=$1
    l_lemma=$2
    l_verdict=$3
    l_flags=$4
    l_out=$(tamarin-prover +RTS -M8G -RTS --prove="$l_lemma" $l_flags "$l_model" 2>&1) || {
        printf '%s\n' "$l_out"
        exit 1
    }
    echo "$l_model --prove=$l_lemma $l_flags:"
    printf '%s\n' "$l_out" | grep -E "^  $l_lemma \((exists|all)-trace" || true
    printf '%s\n' "$l_out" | grep -qE "^  $l_lemma \((exists|all)-traces?\): $l_verdict" || {
        echo "FAIL: Tamarin lemma $l_lemma is not $l_verdict ($l_model --prove=$l_lemma $l_flags)" >&2
        exit 1
    }
}
# As tamarin_lemma_expect, and the model must also pass every wellformedness
# check, its derivation checks given 120 seconds: Tamarin prints a verdict
# after a failed or timed-out check (private#1486 review). Used for
# own_device_directions.spthy; multistage_exchange.spthy also times out at
# the default 5 seconds and passes with 120.
tamarin_wellformed_lemma_expect() {
    w_model=$1
    w_lemma=$2
    w_verdict=$3
    w_flags=$4
    # shellcheck disable=SC2086 # the flags are separate words
    w_out=$(tamarin-prover +RTS -M8G -RTS --derivcheck-timeout=120 --quit-on-warning \
        --prove="$w_lemma" $w_flags "$w_model" 2>&1) || {
        printf '%s\n' "$w_out"
        echo "FAIL: Tamarin stopped on $w_model --prove=$w_lemma $w_flags: a warning or an error" >&2
        exit 1
    }
    echo "$w_model --prove=$w_lemma $w_flags:"
    if printf '%s\n' "$w_out" | grep -qE 'wellformedness checks? failed|Derivation checks timed out'; then
        printf '%s\n' "$w_out" | grep -E -A3 'WARNING|Derivation checks timed out' >&2
        echo "FAIL: $w_model is not wellformed ($w_flags)" >&2
        exit 1
    fi
    printf '%s\n' "$w_out" | grep -E "^  $w_lemma \((exists|all)-trace" || true
    printf '%s\n' "$w_out" | grep -qE "^  $w_lemma \((exists|all)-traces?\): $w_verdict" || {
        echo "FAIL: Tamarin lemma $w_lemma is not $w_verdict ($w_model --prove=$w_lemma $w_flags)" >&2
        exit 1
    }
}
models=vauchi-core/verification
if wants models; then
tamarin_expect "$models/qr_exchange.spthy" verified "" \
    executable session_key_secrecy no_misbinding
# Without identity binding an attacker re-signs the peer's ephemeral key.
tamarin_expect "$models/qr_exchange.spthy" falsified "-DNO_IDENTITY_BINDING" \
    no_misbinding
# Multi-stage exchange v3 (#1217): a saved card is the one its identity's
# holder committed, a phone saves only after its peer accepted it, and a
# peer's DONE means it saved. Each control removes one mechanism; the
# controls and the ADR-071 rebind run one lemma per prover run.
# The multi-stage runs take as long as all the other models together and
# the job has one hour (private#1296, job 18202419158), so they run beside
# the others. Their output is printed, and their verdict taken, after the
# last Quint model of this set.
multistage_log=$(mktemp)
(
tamarin_expect "$models/multistage_exchange.spthy" verified "" \
    executable card_authentic peer_accepted_before_save peer_saved_is_true \
    a_reconnect_is_possible a_key_changes_only_after_a_yes \
    a_rekey_is_with_the_contacts_own_session \
    the_question_follows_the_peers_own_statement \
    a_waiting_phone_saves_only_after_the_holders_yes
tamarin_lemma_expect "$models/multistage_exchange.spthy" card_authentic \
    falsified "-DNO_PAYLOAD_SIG"
tamarin_lemma_expect "$models/multistage_exchange.spthy" peer_accepted_before_save \
    falsified "-DLEGACY_TAG"
tamarin_lemma_expect "$models/multistage_exchange.spthy" peer_accepted_before_save \
    falsified "-DCONFIRM_BEFORE_VERIFY"
tamarin_lemma_expect "$models/multistage_exchange.spthy" peer_saved_is_true \
    falsified "-DNO_LABEL"
# Accepting IN3D again does not break the keyed confirm (defence in depth).
tamarin_lemma_expect "$models/multistage_exchange.spthy" peer_accepted_before_save \
    verified "-DACCEPT_IN3D"
# A repeat exchange (#1285): a contact's key changes only after its person
# said yes, the question follows the peer's own statement, and the phone
# that lost the contact saves only after that yes. One control each.
tamarin_lemma_expect "$models/multistage_exchange.spthy" a_key_changes_only_after_a_yes \
    falsified "-DREKEY_WITHOUT_ASKING"
tamarin_lemma_expect "$models/multistage_exchange.spthy" the_question_follows_the_peers_own_statement \
    falsified "-DSTATEMENT_IN_CLEAR"
tamarin_lemma_expect "$models/multistage_exchange.spthy" a_waiting_phone_saves_only_after_the_holders_yes \
    falsified "-DDONE_LABELS_SHARED"
tamarin_lemma_expect "$models/multistage_exchange.spthy" a_rekey_is_with_the_contacts_own_session \
    falsified "-DNO_PAYLOAD_SIG"
for l in card_authentic peer_accepted_before_save peer_saved_is_true \
    a_key_changes_only_after_a_yes a_rekey_is_with_the_contacts_own_session \
    the_question_follows_the_peers_own_statement \
    a_waiting_phone_saves_only_after_the_holders_yes; do
    tamarin_lemma_expect "$models/multistage_exchange.spthy" "$l" verified "-DREBIND"
done
) > "$multistage_log" 2>&1 &
multistage_pid=$!
tamarin_expect "$models/device_link.spthy" verified "" \
    executable two_parts_executable seed_secrecy part_secrecy \
    initiator_agreement joiner_agreement \
    qr_leak_exposes_seed qr_leak_lets_attacker_choose_joiner_identity
# Without the channel key, snapshot parts leak to the relay.
tamarin_expect "$models/device_link.spthy" falsified "-DPARTS_IN_CLEAR" \
    part_secrecy
tamarin_expect "$models/device_link.spthy" verified "-DHONEST_RELAY" \
    executable two_parts_executable seed_secrecy part_secrecy \
    initiator_agreement joiner_agreement photographed_qr_alone_keeps_the_seed
# Without the code comparison the attacker's own request gets the seed.
tamarin_expect "$models/device_link.spthy" falsified "-DHONEST_RELAY -DNO_CODE_CHECK" \
    photographed_qr_alone_keeps_the_seed
# Candidate v2 (#788): every QR copied, the relay hostile, the code ground.
tamarin_expect "$models/device_link_v2.spthy" verified "" \
    executable seed_secrecy initiator_agreement joiner_agreement
# Without the commitment the attacker grinds its nonce to match the code.
tamarin_expect "$models/device_link_v2.spthy" falsified "-DNO_COMMITMENT" \
    seed_secrecy initiator_agreement
# Without DH the link key alone decrypts the seed.
tamarin_expect "$models/device_link_v2.spthy" falsified "-DNO_DH" \
    seed_secrecy joiner_agreement
# Grinding is that attack: without it the no-commitment design holds.
tamarin_expect "$models/device_link_v2.spthy" verified "-DNO_COMMITMENT -DNO_GRIND" \
    seed_secrecy initiator_agreement joiner_agreement
# Candidate forward-secret device sync (#1090, SC-75): an acknowledged batch
# survives a later seed leak, a retained one does not, and static keys fail.
tamarin_expect "$models/device_sync.spthy" verified "" \
    seed_needs_a_reveal prekey_needs_a_reveal ephemeral_needs_a_reveal \
    executable acked_batch_survives_a_later_seed_leak \
    batch_stays_secret_with_no_reveal seed_holder_reads_what_is_still_retained
tamarin_expect "$models/device_sync.spthy" falsified "-DSTATIC_ONLY" \
    acked_batch_survives_a_later_seed_leak
# Own-device directions with rule E and signed refreshes (private#1486,
# SC-75), one lemma per run: an item of epoch 1 survives a later seed leak,
# one of the seed epoch does not, and only the seed opens it. Rule E as a
# latch writes in the seed epoch after a late refresh moves the sender
# back (its seed-only run is left out: no verdict at 6.8 GB). Unsigned, a
# seed holder on the network becomes both ends of epoch 1.
own=$models/own_device_directions.spthy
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
# Per-device signing (#970, SC-62): a seed holder cannot sign as a pinned device,
# and can still mint a new one. Each flag reintroduces a hole found in review.
tamarin_expect "$models/device_signing.spthy" verified "" \
    seed_needs_a_reveal device_key_needs_a_reveal executable \
    a_pinned_key_never_changes a_seed_holder_cannot_sign_as_a_pinned_device \
    only_a_named_key_is_ever_pinned a_seed_holder_can_mint_a_new_device
tamarin_expect "$models/device_signing.spthy" falsified "-DFORGET_PIN" \
    a_pinned_key_never_changes a_seed_holder_cannot_sign_as_a_pinned_device
tamarin_expect "$models/device_signing.spthy" falsified "-DNO_PRESENCE" \
    only_a_named_key_is_ever_pinned
# Reciprocity confirmation: signature and asymmetric tokens each stop a
# reflected confirmation; only the signature covers a leaked shared key.
tamarin_expect "$models/reciprocity.spthy" verified "" \
    executable confirmed_means_the_peer_confirmed \
    a_leaked_shared_key_also_needs_the_identity_key
tamarin_expect "$models/reciprocity.spthy" falsified "-DNO_SIGNATURE" \
    a_leaked_shared_key_also_needs_the_identity_key
tamarin_expect "$models/reciprocity.spthy" falsified "-DNO_SIGNATURE -DSYMMETRIC_TOKENS" \
    confirmed_means_the_peer_confirmed
# Recovery acceptance (#796): both rekey designs; the remote one cannot
# authenticate John to Alice, which the exists-trace lemma records.
tamarin_expect "$models/recovery_acceptance.spthy" verified "" \
    executable accept_needs_the_real_recovery john_key_secrecy \
    a_stranger_can_rekey_with_the_recovering_user
tamarin_expect "$models/recovery_acceptance.spthy" verified "-DIN_PERSON" \
    executable accept_needs_the_real_recovery john_key_secrecy \
    alice_rekeys_only_with_an_accepting_contact
# Without #797's check the stolen device and one corrupted helper suffice.
tamarin_expect "$models/recovery_acceptance.spthy" falsified "-DNO_LOST_KEY_CHECK" \
    accept_needs_the_real_recovery
# Social recovery, then rekeying online with every old contact (#796):
# the guardian backup gives Alice each contact's identity key, so both
# sides authenticate although the thief holds the shared keys.
tamarin_expect "$models/social_recovery.spthy" verified "" \
    executable backup_needs_both_guardians john_rekeys_only_with_the_real_alice \
    alice_rekeys_only_with_the_real_john new_key_secrecy
tamarin_expect "$models/social_recovery.spthy" falsified "-DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "$models/social_recovery.spthy" falsified "-DNO_PROOF_CHECK" \
    john_rekeys_only_with_the_real_alice
tamarin_expect "$models/social_recovery.spthy" falsified "-DNO_ANSWER_SIGNATURE" \
    alice_rekeys_only_with_the_real_john
tamarin_expect "$models/social_recovery.spthy" verified "-DGROUP_OF_TWO" \
    backup_needs_both_guardians a_group_mate_can_stand_in
tamarin_expect "$models/social_recovery.spthy" falsified "-DGROUP_OF_TWO -DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "$models/social_recovery.spthy" verified "-DTHREE_GROUPS" \
    executable backup_needs_both_guardians a_group_mate_can_stand_in
tamarin_expect "$models/social_recovery.spthy" falsified "-DTHREE_GROUPS -DONE_GUARDIAN" \
    backup_needs_both_guardians
tamarin_expect "$models/social_recovery.spthy" falsified "-DUNBOUND_ANSWER" \
    alice_rekeys_only_with_the_real_john
# The next identity registered in advance (#796, P25): its seed stays
# secret with the old phone stolen unless a P19 quorum of policy guardians,
# the sealed paper with the password, or the new phone leaks.
tamarin_expect "$models/next_identity.spthy" verified "" \
    executable next_seed_secrecy
tamarin_expect "$models/next_identity.spthy" falsified "-DMAJORITY" next_seed_secrecy
tamarin_expect "$models/next_identity.spthy" falsified "-DPAPER_UNSEALED" next_seed_secrecy
tamarin_expect "$models/next_identity.spthy" falsified "-DPIECES_ON_PHONE" next_seed_secrecy
# Social recovery restoring the same identity (#796, P32): the phone
# adopts only the claimed identity although anyone can seal another
# backup's shares to its recovery key; the backup needs every group.
tamarin_expect "$models/same_identity_restore.spthy" verified "" \
    executable restore_adopts_only_the_claimed_identity backup_needs_a_share_of_every_group
tamarin_expect "$models/same_identity_restore.spthy" falsified "-DNO_TARGET_CHECK" \
    restore_adopts_only_the_claimed_identity
# Card updates (#757): the signature binds the recipient, and the version
# floor stops a relay that only reorders from rolling a card back.
tamarin_expect "$models/card_update.spthy" verified "" \
    executable update_comes_from_the_sender_for_this_recipient \
    each_update_is_applied_once changes_stay_secret
tamarin_expect "$models/card_update.spthy" falsified "-DNO_RECIPIENT_BINDING" \
    update_comes_from_the_sender_for_this_recipient
tamarin_expect "$models/card_update.spthy" falsified "-DNO_VERSION_FLOOR" \
    no_rollback
# One lemma per run: the other lemmas are not what these flags are for.
# The nonce check has no control that removes it (the model's header says
# why); the second line is a witness that a double application is
# reachable at all, an exists-trace lemma that must be verified.
tamarin_lemma_expect "$models/card_update.spthy" changes_stay_secret \
    falsified "-DPLAINTEXT_UPDATES"
tamarin_lemma_expect "$models/card_update.spthy" \
    a_leaked_sender_key_applies_one_update_twice verified "-DSENDER_KEY_LEAKS"

# Duress cover (#811, ADR-032): a coercer watching the wire cannot tell a
# duress unlock that sends cover from a normal unlock that sends their
# edit — unless they also extract the ratchet keys, the design's limit.
tamarin_diff_expect "$models/duress_cover.spthy" verified ""
tamarin_diff_expect "$models/duress_cover.spthy" falsified "-DCOERCER_HOLDS_RATCHET"
tamarin_expect "$models/ble_advertisement.spthy" verified "" \
    executable scanner_connects_to_the_displayer_it_scanned
tamarin_expect "$models/ble_advertisement.spthy" falsified "-DNO_SCAN_BINDING" \
    scanner_connects_to_the_displayer_it_scanned
tamarin_diff_expect "$models/ble_advertisement.spthy" verified "-DUNLINKABILITY"
tamarin_diff_expect "$models/ble_advertisement.spthy" falsified "-DUNLINKABILITY -DKEY_DERIVED_TOKEN"
tamarin_diff_expect "$models/mailbox_token.spthy" verified ""
tamarin_diff_expect "$models/mailbox_token.spthy" falsified "-DSTABLE_TOKEN"
tamarin_expect "$models/link_exchange.spthy" verified "" \
    executable contact_only_after_approval
tamarin_expect "$models/link_exchange.spthy" falsified "-DFIRST_OPENER" \
    contact_only_after_approval
tamarin_expect "$models/link_exchange.spthy" falsified "-DPIN_CONFIRMED" \
    contact_only_after_approval
tamarin_expect "$models/link_exchange.spthy" falsified "-DCODE_IN_LINK" \
    contact_only_after_approval
fi # wants models
# The six capped runs took 18 minutes on CI (job 17540297472): extended.
if wants extended; then
tamarin_lemma_expect "$models/ble_handshake.spthy" executable verified ""
tamarin_lemma_expect "$models/ble_handshake.spthy" session_key_secrecy verified ""
tamarin_lemma_expect "$models/ble_handshake.spthy" scanner_binds_the_displayer verified ""
tamarin_lemma_expect "$models/ble_handshake.spthy" scanner_binds_the_displayer falsified "-DRADIO_ONLY"
tamarin_lemma_expect "$models/ble_handshake.spthy" displayer_binds_the_scanner falsified ""
tamarin_lemma_expect "$models/ble_handshake.spthy" displayer_binds_the_scanner falsified "-DQR_PRIVATE"
fi # wants extended

# ── Quint ─────────────────────────────────────────────────────────────
# The device-link host and joiner machines (#757, #808). `quint verify`
# runs Apalache, which needs Java 17+; Quint fetches Apalache and its
# evaluator into $HOME/.quint, so HOME points into the cache.
NODE_VERSION=22.20.0
JRE_VERSION=21.0.8_9
QUINT_VERSION=0.33.0
if { wants models || wants extended; } && [ ! -x "$FORMAL_HOME/node/bin/node" ]; then
    scratch=$(mktemp -d)
    fetch "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-x64.tar.gz" "$scratch/node.tar.gz"
    mkdir -p "$FORMAL_HOME/node"
    tar -xzf "$scratch/node.tar.gz" -C "$FORMAL_HOME/node" --strip-components=1
    rm -rf "$scratch"
fi
if { wants models || wants extended; } && [ ! -x "$FORMAL_HOME/jre/bin/java" ]; then
    scratch=$(mktemp -d)
    jre_tag=$(printf '%s' "$JRE_VERSION" | sed 's/_/%2B/')
    fetch "https://github.com/adoptium/temurin21-binaries/releases/download/jdk-$jre_tag/OpenJDK21U-jre_x64_linux_hotspot_$JRE_VERSION.tar.gz" "$scratch/jre.tar.gz"
    mkdir -p "$FORMAL_HOME/jre"
    tar -xzf "$scratch/jre.tar.gz" -C "$FORMAL_HOME/jre" --strip-components=1
    rm -rf "$scratch"
fi
JAVA_HOME=$FORMAL_HOME/jre
PATH="$FORMAL_HOME/node/bin:$JAVA_HOME/bin:$FORMAL_HOME/quint/node_modules/.bin:$PATH"
export JAVA_HOME PATH
if { wants models || wants extended; } && ! quint --version 2>/dev/null | grep -qx "$QUINT_VERSION"; then
    npm install --prefix "$FORMAL_HOME/quint" --no-audit --no-fund \
        "@informalsystems/quint@$QUINT_VERSION"
fi
quint_home=$FORMAL_HOME/quint-home
mkdir -p "$quint_home"
# quint_expect <main> <ok|violation> <run|verify> <invariant>: exhaustive
# `verify` for the claims, the simulator for controls that must break.
quint_expect() {
    q_model=$1
    q_main=$2
    q_verdict=$3
    q_mode=$4
    q_invariant=$5
    # Both violations the model found took 12 steps; 15 keeps a margin
    # without Apalache's cost at 25, which ran 33 minutes on CI. The
    # simulator's Rust evaluator needs glibc 2.39, newer than this image's.
    if [ "$q_mode" = verify ]; then
        set -- verify --max-steps=15
    elif [ "$q_mode" = inductive ]; then
        # q_invariant names "<inductive>:<implied>"; unbounded in depth.
        set -- verify "--inductive-invariant=${q_invariant%%:*}"
        q_invariant=${q_invariant#*:}
    else
        set -- run --backend=typescript --max-steps=40 --max-samples=20000 --seed=7
    fi
    q_out=$(HOME=$quint_home quint "$@" --main="$q_main" --invariant="$q_invariant" \
        "vauchi-app/verification/$q_model" 2>&1) || true
    echo "$q_model $q_main $q_mode $q_invariant:"
    printf '%s\n' "$q_out" | grep -E '^\[(ok|violation)\]' || true
    printf '%s\n' "$q_out" | grep -q "^\[$q_verdict\]" || {
        printf '%s\n' "$q_out" | tail -20
        echo "FAIL: Quint invariant $q_invariant is not $q_verdict ($q_main $q_mode)" >&2
        exit 1
    }
}
# quint_trace <model> <main> <prefix>: an instance's witness traces, each
# an explicit run that must reach the state it asserts (CC-27: the forks
# and the stall show the checks are not vacuous).
quint_trace() {
    q_out=$(HOME=$quint_home quint test --backend=typescript --main="$2" --match="^$3" \
        "vauchi-app/verification/$1" 2>&1) || true
    echo "$1 $2 traces $3:"
    printf '%s\n' "$q_out" | grep -E '^ +ok ' || true
    printf '%s\n' "$q_out" | grep -q 'passed' && ! printf '%s\n' "$q_out" | grep -q 'failed' || {
        printf '%s\n' "$q_out" | tail -20
        echo "FAIL: Quint traces $3 of $2 do not all pass" >&2
        exit 1
    }
}
if wants models; then
# The one successor of an identity or policy (private#796, P11, P19):
# one-per-group sign-once forks, a split sign-once stalls, ballots carry a
# certified value into a retry, a rolled-back device forks P1's majority
# but not P19's quorum (that trace shows one promise set, not all).
quint_trace guardian_succession.qnt naive naive_
quint_trace guardian_succession.qnt sign_once sign_once_
quint_trace guardian_succession.qnt ballots ballots_
quint_trace guardian_succession.qnt ballots_rolled_back rolled_back_
quint_trace guardian_succession.qnt tolerant_rolled_back tolerant_
# Chained decisions: a recovery competes with a policy change, the next
# decision goes to the new guardians, a lost phone is recovered again;
# deleting retired keys closes the old decision, stolen undeleted ones
# fork a contact offline since the handover (P23's accepted exposure).
quint_trace guardian_history.qnt deleted_keys '(history|deleted)_'
quint_trace guardian_history.qnt stolen_old_keys '(history|stolen)_'
# Unbounded in run length for five guardians, three ballots, two values:
# P19 with one forgetful device keeps one value chosen; P1's majority with
# it does not.
quint_expect guardian_voting.qnt crash_only ok inductive inv:one_value_chosen
quint_expect guardian_voting.qnt tolerant ok inductive inv:one_value_chosen
quint_expect guardian_voting.qnt majority_with_a_faulty_device violation inductive inv:one_value_chosen
quint_expect device_link_machines.qnt reliable_relay ok verify no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt reliable_relay ok verify joiner_seed_implies_registered
# Without the host's expiry check the host registers a device whose
# joiner gave up; a lost response still does, which #808 leaves open.
quint_expect device_link_machines.qnt before_808 violation run no_device_registered_for_a_failed_joiner
quint_expect device_link_machines.qnt lossy_relay violation run no_device_registered_for_a_failed_joiner
multistage_status=0
wait "$multistage_pid" || multistage_status=$?
cat "$multistage_log"
rm -f "$multistage_log"
[ "$multistage_status" = 0 ] || {
    echo "FAIL: the multi-stage exchange runs above" >&2
    exit 1
}
fi # wants models
# Each Apalache verify runs for about 80 s on CI; the eight below are the
# extended set (private#842).
if wants extended; then
# The BLE chrome's stall deadline left the handshake machine holding the
# link (private#842): three violations before #843, none now that a failure
# and a Retry cancel the machine.
for q_inv in no_live_machine_behind_a_failed_screen a_retry_starts_from_no_machine \
    a_contact_is_persisted_only_on_a_live_screen; do
    quint_expect ble_exchange_machine.qnt before_843 violation run "$q_inv"
    quint_expect ble_exchange_machine.qnt failure_cancels_the_machine ok verify "$q_inv"
done
# A multi-stage phase never outlives its budget; random simulation cannot
# draw the 13 silent ticks the sentinel needs, so both run under Apalache.
quint_expect multi_stage_machine.qnt main_today ok verify no_phase_outlives_its_budget
quint_expect multi_stage_machine.qnt no_step_timeout violation verify no_phase_outlives_its_budget
fi # wants extended
echo "formal verification OK ($FORMAL_SET)"
