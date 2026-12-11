#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Runs Core's formal checks (#757): the Kani parser proofs, the Tamarin
# protocol models and the Quint model of the device-link machines. Each
# model's expectations and failing controls live beside it in `<model>.checks.sh`,
# so a weakened lemma or invariant cannot pass unnoticed.
#
# Usage: [FORMAL_SET=code|models|gate|extended|all] \
#        [FORMAL_PROVER=tamarin|quint|all] \
#        [FORMAL_CHANGED_ONLY=1] [FORMAL_CHANGED_FILES=...] \
#        ci/formal-verification.sh
#        (from the core repo root)
# Tools are cached under $FORMAL_HOME (default: ./.formal).
#
# FORMAL_SET picks what runs. `code` checks Rust: the Kani harnesses and
# the wipe tests, about 16 minutes. `models` checks the hand-written
# models, which read no Rust: the Tamarin models and the device-link
# Quint verifies. CI runs each on the merge requests that change what it
# checks (private#1032); on merge requests `FORMAL_CHANGED_ONLY=1` scopes
# `models` to the `.spthy`/`.qnt`/`.checks.sh` files changed against the
# MR baseline, falling back to the full set if this harness changes, any
# unrecognized verification file changes, or the git baseline cannot be
# resolved. Nightly schedules, release tags, and local runs execute the
# full set. `gate` is both `code` and `models`; `extended` is the slow
# Bluetooth and multi-stage Apalache models (private#842) and the
# identity-move model's sampled invariants (private#1098); `all` is both.
#
# FORMAL_PROVER keeps `models` and `extended` to one prover's models,
# `tamarin` or `quint` (default `all`, both). The models set took the whole
# hour of one job, so CI runs it as two, one per prover, in parallel
# (private#1597).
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
FORMAL_PROVER=${FORMAL_PROVER:-all}
case "$FORMAL_PROVER" in
    tamarin | quint) set_label="$FORMAL_SET, $FORMAL_PROVER" ;;
    all) set_label=$FORMAL_SET ;;
    *)
        echo "FAIL: FORMAL_PROVER must be tamarin, quint or all, not '$FORMAL_PROVER'" >&2
        exit 2
        ;;
esac
proves() {
    [ "$FORMAL_PROVER" = all ] || [ "$FORMAL_PROVER" = "$1" ]
}

KANI_VERSION=0.68.0
TAMARIN_VERSION=1.12.0
MAUDE_VERSION=3.5.1
NODE_VERSION=22.20.0
JRE_VERSION=21.0.8_9
QUINT_VERSION=0.33.0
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

# ── Model registry & changed-only selection ───────────────────────────
# Every Tamarin and Quint model has a paired `<model>.checks.sh` file
# verified by ci/tests/formal-changed-only.test.sh.
models=vauchi-core/verification
TAMARIN_MODELS="
vauchi-core/verification/qr_exchange.spthy
vauchi-core/verification/multistage_exchange.spthy
vauchi-core/verification/device_link.spthy
vauchi-core/verification/device_link_v2.spthy
vauchi-core/verification/device_sync.spthy
vauchi-core/verification/own_device_directions.spthy
vauchi-core/verification/device_signing.spthy
vauchi-core/verification/reciprocity.spthy
vauchi-core/verification/recovery_acceptance.spthy
vauchi-core/verification/social_recovery.spthy
vauchi-core/verification/next_identity.spthy
vauchi-core/verification/same_identity_restore.spthy
vauchi-core/verification/card_update.spthy
vauchi-core/verification/duress_cover.spthy
vauchi-core/verification/ble_advertisement.spthy
vauchi-core/verification/mailbox_token.spthy
vauchi-core/verification/link_exchange.spthy
"
TAMARIN_EXTENDED="
vauchi-core/verification/ble_handshake.spthy
"
QUINT_MODELS="
vauchi-app/verification/guardian_succession.qnt
vauchi-app/verification/guardian_history.qnt
vauchi-app/verification/guardian_voting.qnt
vauchi-app/verification/identity_moves.qnt
vauchi-app/verification/device_link_machines.qnt
"
# A model in both Quint sets has its checks file sourced in each, with
# checks_set naming the set, so it can keep a slow sampler out of `models`.
QUINT_EXTENDED="
vauchi-app/verification/ble_exchange_machine.qnt
vauchi-app/verification/multi_stage_machine.qnt
vauchi-app/verification/identity_moves.qnt
"
ALL_REGISTERED_MODELS="$TAMARIN_MODELS
$TAMARIN_EXTENDED
$QUINT_MODELS
$QUINT_EXTENDED"

is_registered_model() {
    printf '%s\n' "$ALL_REGISTERED_MODELS" | grep -qxF -- "$1"
}

resolve_mr_changed_files() {
    # On merge_train, CI_MERGE_REQUEST_TARGET_BRANCH_SHA..HEAD intentionally
    # covers models changed by earlier unmerged train cars as a sound superset.
    case "${CI_MERGE_REQUEST_EVENT_TYPE:-}" in
        merged_result | merge_train)
            mr_base=${CI_MERGE_REQUEST_TARGET_BRANCH_SHA:-}
            ;;
        detached)
            mr_base=${CI_MERGE_REQUEST_DIFF_BASE_SHA:-}
            ;;
        *)
            return 1
            ;;
    esac
    case "$mr_base" in
        '' | *[!0-9a-fA-F]* | 0000000000000000000000000000000000000000)
            return 1
            ;;
    esac
    [ "${#mr_base}" -eq 40 ] || return 1
    if ! git cat-file -e "${mr_base}^{commit}" 2>/dev/null; then
        git fetch -q --no-tags --depth=1 origin "$mr_base" 2>/dev/null || return 1
    fi
    changed_list=$(git -c core.quotepath=false diff --no-renames --name-only "$mr_base" HEAD 2>/dev/null) || return 1
    [ -n "$changed_list" ] || return 1
    return 0
}

verify_all_models_registered() {
    reg_tmp=$(mktemp)
    find vauchi-core/verification vauchi-app/verification \
        \( -name '*.spthy' -o -name '*.qnt' \) 2>/dev/null | sort > "$reg_tmp"
    unregistered=""
    while IFS= read -r r_path; do
        [ -n "$r_path" ] || continue
        if ! is_registered_model "$r_path"; then
            unregistered=$r_path
            break
        fi
    done < "$reg_tmp"
    rm -f "$reg_tmp"
    if [ -n "$unregistered" ]; then
        echo "FAIL: $unregistered is not registered in ci/formal-verification.sh" >&2
        exit 1
    fi
}

run_all_models=1
selected_models=""
if wants models || wants extended; then
    verify_all_models_registered
    if [ -n "${FORMAL_CHANGED_FILES:-}" ]; then
        changed_list=$FORMAL_CHANGED_FILES
        run_all_models=0
    elif [ "${FORMAL_CHANGED_ONLY:-0}" = "1" ] && [ -n "${CI_MERGE_REQUEST_IID:-}" ]; then
        if resolve_mr_changed_files; then
            run_all_models=0
        else
            echo "formal-verification: cannot resolve MR diff base; running full $FORMAL_SET set" >&2
            run_all_models=1
        fi
    fi

    if [ "$run_all_models" = "0" ]; then
        changed_tmp=$(mktemp)
        selector_error=""
        printf '%s\n' "$changed_list" > "$changed_tmp"
        while IFS= read -r c_path; do
            [ -n "$c_path" ] || continue
            case "$c_path" in
                \"*)
                    run_all_models=1
                    ;;
                ci/formal-verification.sh)
                    run_all_models=1
                    ;;
                vauchi-core/verification/*/* | vauchi-app/verification/*/*)
                    case "$c_path" in
                        *.spthy | *.qnt)
                            if [ -e "$c_path" ] && ! is_registered_model "$c_path"; then
                                selector_error="$c_path is not registered in ci/formal-verification.sh"
                                break
                            fi
                            ;;
                    esac
                    run_all_models=1
                    ;;
                vauchi-core/verification/*.spthy)
                    if [ -e "$c_path" ] && ! is_registered_model "$c_path"; then
                        selector_error="$c_path is not registered in ci/formal-verification.sh"
                        break
                    fi
                    selected_models="$selected_models
$c_path"
                    ;;
                vauchi-core/verification/*.checks.sh)
                    c_model="${c_path%.checks.sh}.spthy"
                    if [ -e "$c_path" ] && [ ! -e "$c_model" ]; then
                        selector_error="orphan check file $c_path has no matching $c_model"
                        break
                    fi
                    if [ -e "$c_model" ] && ! is_registered_model "$c_model"; then
                        selector_error="$c_model is not registered in ci/formal-verification.sh"
                        break
                    fi
                    selected_models="$selected_models
$c_model"
                    ;;
                vauchi-app/verification/*.qnt)
                    if [ -e "$c_path" ] && ! is_registered_model "$c_path"; then
                        selector_error="$c_path is not registered in ci/formal-verification.sh"
                        break
                    fi
                    selected_models="$selected_models
$c_path"
                    ;;
                vauchi-app/verification/*.checks.sh)
                    c_model="${c_path%.checks.sh}.qnt"
                    if [ -e "$c_path" ] && [ ! -e "$c_model" ]; then
                        selector_error="orphan check file $c_path has no matching $c_model"
                        break
                    fi
                    if [ -e "$c_model" ] && ! is_registered_model "$c_model"; then
                        selector_error="$c_model is not registered in ci/formal-verification.sh"
                        break
                    fi
                    selected_models="$selected_models
$c_model"
                    ;;
                vauchi-core/verification/* | vauchi-app/verification/*)
                    run_all_models=1
                    ;;
            esac
        done < "$changed_tmp"
        rm -f "$changed_tmp"
        if [ -n "$selector_error" ]; then
            echo "FAIL: $selector_error" >&2
            exit 1
        fi
    fi
fi

model_selected() {
    [ "$run_all_models" = "1" ] && return 0
    printf '%s\n' "$selected_models" | grep -qxF -- "$1"
}

active_tamarin_models=""
active_tamarin_extended=""
active_quint_models=""
active_quint_extended=""
if wants models; then
    for m in $TAMARIN_MODELS; do
        if proves tamarin && model_selected "$m"; then
            active_tamarin_models="$active_tamarin_models $m"
        fi
    done
    for m in $QUINT_MODELS; do
        if proves quint && model_selected "$m"; then
            active_quint_models="$active_quint_models $m"
        fi
    done
fi
if wants extended; then
    for m in $TAMARIN_EXTENDED; do
        if proves tamarin && model_selected "$m"; then
            active_tamarin_extended="$active_tamarin_extended $m"
        fi
    done
    for m in $QUINT_EXTENDED; do
        if proves quint && model_selected "$m"; then
            active_quint_extended="$active_quint_extended $m"
        fi
    done
fi

need_tamarin=0
if [ -n "$active_tamarin_models" ] || [ -n "$active_tamarin_extended" ]; then
    need_tamarin=1
fi
need_quint=0
if [ -n "$active_quint_models" ] || [ -n "$active_quint_extended" ]; then
    need_quint=1
fi

if { wants models || wants extended; } && [ "$run_all_models" = "0" ]; then
    if [ "$need_tamarin" = "0" ] && [ "$need_quint" = "0" ]; then
        echo "formal verification OK ($set_label: no changed models in set)"
        exit 0
    fi
    echo "formal-verification: changed-only mode ($set_label):$active_tamarin_models$active_tamarin_extended$active_quint_models$active_quint_extended"
fi

# ── Tamarin ───────────────────────────────────────────────────────────
if [ "$need_tamarin" = "1" ] && [ ! -x "$FORMAL_HOME/bin/tamarin-prover" ]; then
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

prover_runs=0

# run_model_checks <checks file> [models|extended]: the checks file reads
# the set as checks_set.
run_model_checks() {
    r_checks=$1
    checks_set=${2:-models}
    if [ ! -f "$r_checks" ]; then
        echo "FAIL: missing check file $r_checks" >&2
        exit 1
    fi
    r_before=$prover_runs
    # shellcheck disable=SC1090 # dynamic per-model check file
    . "$r_checks"
    if [ "$prover_runs" -le "$r_before" ]; then
        echo "FAIL: $r_checks ran no prover checks in the $checks_set set" >&2
        exit 1
    fi
}

# Tamarin reads files in the locale's encoding; CI images default to C,
# where the model's UTF-8 comments fail to decode.
LC_ALL=C.UTF-8
export LC_ALL
# tamarin_expect <model> <verdict> "<flags>" <lemma>...: every lemma must
# reach <verdict> (verified or falsified) with those -D flags.
tamarin_expect() {
    prover_runs=$((prover_runs + 1))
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
    prover_runs=$((prover_runs + 1))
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
    prover_runs=$((prover_runs + 1))
    l_model=$1
    l_lemma=$2
    l_verdict=$3
    l_flags=$4
    # shellcheck disable=SC2086 # the flags are separate words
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
    prover_runs=$((prover_runs + 1))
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

multistage_pid=""
multistage_log=""
if [ -n "$active_tamarin_models" ]; then
    for m in $active_tamarin_models; do
        if [ "$m" = "$models/multistage_exchange.spthy" ]; then
            # The multi-stage runs take as long as all the other models together
            # and the job has one hour (private#1296, job 18202419158), so they
            # run beside the others. Their output is printed, and their verdict
            # taken, after the last other model of this set: the last Quint
            # model, or in the Tamarin job (private#1597) the last Tamarin one.
            multistage_log=$(mktemp)
            (
                run_model_checks "vauchi-core/verification/multistage_exchange.checks.sh"
            ) > "$multistage_log" 2>&1 &
            multistage_pid=$!
        else
            run_model_checks "${m%.spthy}.checks.sh"
        fi
    done
fi
if [ -n "$active_tamarin_extended" ]; then
    for m in $active_tamarin_extended; do
        run_model_checks "${m%.spthy}.checks.sh" extended
    done
fi

# ── Quint ─────────────────────────────────────────────────────────────
# The device-link host and joiner machines (#757, #808). `quint verify`
# runs Apalache, which needs Java 17+; Quint fetches Apalache and its
# evaluator into $HOME/.quint, so HOME points into the cache.
if [ "$need_quint" = "1" ] && [ ! -x "$FORMAL_HOME/node/bin/node" ]; then
    scratch=$(mktemp -d)
    fetch "https://nodejs.org/dist/v$NODE_VERSION/node-v$NODE_VERSION-linux-x64.tar.gz" "$scratch/node.tar.gz"
    mkdir -p "$FORMAL_HOME/node"
    tar -xzf "$scratch/node.tar.gz" -C "$FORMAL_HOME/node" --strip-components=1
    rm -rf "$scratch"
fi
if [ "$need_quint" = "1" ] && [ ! -x "$FORMAL_HOME/jre/bin/java" ]; then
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
if [ "$need_quint" = "1" ] && ! quint --version 2>/dev/null | grep -qx "$QUINT_VERSION"; then
    npm install --prefix "$FORMAL_HOME/quint" --no-audit --no-fund \
        "@informalsystems/quint@$QUINT_VERSION"
fi
quint_home=$FORMAL_HOME/quint-home
mkdir -p "$quint_home"
# quint_expect <model> <main> <ok|violation> <run|verify|inductive> <invariant>:
# exhaustive `verify` for the claims, the simulator for controls that must break.
quint_expect() {
    prover_runs=$((prover_runs + 1))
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
    prover_runs=$((prover_runs + 1))
    q_out=$(HOME=$quint_home quint test --backend=typescript --main="$2" --match="^$3" \
        "vauchi-app/verification/$1" 2>&1) || true
    echo "$1 $2 traces $3:"
    printf '%s\n' "$q_out" | grep -E '^ +ok ' || true
    if ! printf '%s\n' "$q_out" | grep -q 'passed' || printf '%s\n' "$q_out" | grep -q 'failed'; then
        printf '%s\n' "$q_out" | tail -20
        echo "FAIL: Quint traces $3 of $2 do not all pass" >&2
        exit 1
    fi
}
if [ -n "$active_quint_models" ]; then
    for m in $active_quint_models; do
        run_model_checks "${m%.qnt}.checks.sh"
    done
fi
if [ -n "$multistage_pid" ]; then
    multistage_status=0
    wait "$multistage_pid" || multistage_status=$?
    cat "$multistage_log"
    rm -f "$multistage_log"
    [ "$multistage_status" = 0 ] || {
        echo "FAIL: the multi-stage exchange runs above" >&2
        exit 1
    }
fi
if [ -n "$active_quint_extended" ]; then
    for m in $active_quint_extended; do
        run_model_checks "${m%.qnt}.checks.sh" extended
    done
fi
echo "formal verification OK ($set_label)"
