#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# On merge requests, test:formal-models-tamarin and test:formal-models-quint
# (one job per prover, vauchi/private#1597) run only the Tamarin and Quint models
# changed in the MR (including changes to a model's paired .checks.sh), while
# falling back to the full suite whenever ci/formal-verification.sh itself
# changes, any unrecognized file under */verification/ changes, git diff
# baseline resolution fails, or the run is not an MR (nightly schedules,
# release tags, local runs).
#
# This self-test uses stub provers (the Tamarin stub as in
# formal-lane.test.sh, the same Quint stub formal-quint-stub.sh) so no real
# prover is started.
#
# Usage: ci/tests/formal-changed-only.test.sh [formal-script] [ci-config]
#        (from the core repo root)

set -eu

script=${1:-ci/formal-verification.sh}
ci_config=${2:-.gitlab-ci.yml}
failures=0

fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

pass() {
    echo "PASS: $1"
}

home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
mkdir -p "$home/bin" "$home/node/bin" "$home/jre/bin" "$home/quint/node_modules/.bin"

cat > "$home/bin/tamarin-prover" << 'EOF'
#!/bin/sh
[ -n "${STUB_TAMARIN_LOG:-}" ] && printf '%s\n' "$*" >> "$STUB_TAMARIN_LOG"
model=""
for arg in "$@"; do
    case "$arg" in *.spthy) model=$arg ;; esac
done
case "$model" in
    *"${STUB_MODEL_WITHOUT_VERDICTS:-none}") exit 0 ;;
esac
for lemma in $(sed -n 's/^lemma \([a-z_]*\).*/\1/p' "$model"); do
    echo "  $lemma (all-traces): verified (1 steps)"
    echo "  $lemma (all-traces): falsified - found trace (1 steps)"
done
echo "  DiffLemma:  Observational_equivalence : verified (1 steps)"
echo "  DiffLemma:  Observational_equivalence : falsified - found trace (1 steps)"
EOF

STUB_QUINT_VERSION=$(sed -n 's/^QUINT_VERSION=//p' "$script")
export STUB_QUINT_VERSION
cp "$(dirname "$0")/formal-quint-stub.sh" "$home/quint/node_modules/.bin/quint"

printf '#!/bin/sh\n' > "$home/node/bin/node"
printf '#!/bin/sh\n' > "$home/jre/bin/java"
chmod +x "$home/bin/tamarin-prover" "$home/quint/node_modules/.bin/quint" \
    "$home/node/bin/node" "$home/jre/bin/java"

# 1. Every model (recursively) has a paired .checks.sh and is registered by
#    exact line in the script; no orphan .checks.sh exists anywhere under
#    */verification/.
for f in $(find vauchi-core/verification -name '*.spthy' | sort); do
    base=${f%.spthy}
    [ -f "$base.checks.sh" ] || fail "missing paired check file $base.checks.sh"
    grep -qxF -- "$f" "$script" || fail "$f is not registered in $script"
done
for f in $(find vauchi-core/verification -name '*.checks.sh' | sort); do
    base=${f%.checks.sh}
    [ -f "$base.spthy" ] || fail "orphan check file $f has no matching $base.spthy"
done
for f in $(find vauchi-app/verification -name '*.qnt' | sort); do
    base=${f%.qnt}
    [ -f "$base.checks.sh" ] || fail "missing paired check file $base.checks.sh"
    grep -qxF -- "$f" "$script" || fail "$f is not registered in $script"
done
for f in $(find vauchi-app/verification -name '*.checks.sh' | sort); do
    base=${f%.checks.sh}
    [ -f "$base.qnt" ] || fail "orphan check file $f has no matching $base.qnt"
done

# 2. Single Tamarin model changed: runs only that model and skips Quint.
tlog=$home/tamarin.log
qlog=$home/quint.log
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/device_link.spthy" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "single changed Tamarin model exited $status"
grep -qF 'device_link.spthy' "$tlog" || fail "device_link.spthy did not run"
if grep -qF 'qr_exchange.spthy' "$tlog" || grep -qF 'multistage_exchange.spthy' "$tlog" || grep -qF 'own_device_directions.spthy' "$tlog"; then
    fail "unchanged Tamarin models ran when only device_link.spthy changed"
fi
[ ! -s "$qlog" ] || fail "Quint ran when only a Tamarin model changed"
pass "single changed Tamarin model runs only itself and skips Quint"

# 3. Single Tamarin .checks.sh changed: maps to its sibling .spthy only.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/device_link.checks.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "single changed Tamarin .checks.sh exited $status"
grep -qF 'device_link.spthy' "$tlog" || fail "device_link.checks.sh did not run device_link.spthy"
if grep -qF 'qr_exchange.spthy' "$tlog"; then
    fail "unchanged Tamarin models ran when only device_link.checks.sh changed"
fi
[ ! -s "$qlog" ] || fail "Quint ran when only device_link.checks.sh changed"
pass "changed Tamarin .checks.sh runs only its paired model"

# 4. Failing selected model still fails the script.
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/device_link.spthy" \
    STUB_MODEL_WITHOUT_VERDICTS=device_link.spthy \
    sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a failing selected model left the script at exit 0"
pass "failing selected model fails the run"

# 5. Single Quint model changed: runs only that Quint model and skips Tamarin.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-app/verification/device_link_machines.qnt" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "single changed Quint model exited $status"
grep -qF 'device_link_machines.qnt' "$qlog" || fail "device_link_machines.qnt did not run"
if grep -qF 'guardian_voting.qnt' "$qlog" || grep -qF 'guardian_succession.qnt' "$qlog"; then
    fail "unchanged Quint models ran when only device_link_machines.qnt changed"
fi
[ ! -s "$tlog" ] || fail "Tamarin ran when only a Quint model changed"
pass "single changed Quint model runs only itself and skips Tamarin"

# 6. Single Quint .checks.sh changed: runs only that Quint model.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-app/verification/guardian_voting.checks.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "single changed Quint .checks.sh exited $status"
grep -qF 'guardian_voting.qnt' "$qlog" || fail "guardian_voting.checks.sh did not run guardian_voting.qnt"
if grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "unchanged Quint models ran when only guardian_voting.checks.sh changed"
fi
[ ! -s "$tlog" ] || fail "Tamarin ran when only guardian_voting.checks.sh changed"
pass "changed Quint .checks.sh runs only its paired model"

# 7. Harness changed (ci/formal-verification.sh): fails closed to full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/device_link.spthy
ci/formal-verification.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "harness change exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'multistage_exchange.spthy' "$tlog" ||
    ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "harness change did not fall back to the full models set"
fi
pass "harness change fails closed to full suite"

# 8. Unrecognized file under verification/: fails closed to full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/shared.inc" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "unrecognized verification file exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "unrecognized file under verification/ did not fall back to full suite"
fi
pass "unrecognized verification file fails closed to full suite"

# 9. Extended-only model changed while FORMAL_SET=models: runs no models, exits 0.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/ble_handshake.spthy" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "extended-only change in models set exited $status"
[ ! -s "$tlog" ] && [ ! -s "$qlog" ] || fail "models ran when only an extended model changed"
printf '%s\n' "$out" | grep -qF 'formal verification OK (models' ||
    fail "extended-only change did not print OK line"
pass "extended-only change skips models set cleanly"

# 10. FORMAL_CHANGED_ONLY=1 without CI_MERGE_REQUEST_IID (schedule/tag/local): full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID="" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "schedule/tag run exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "schedule/tag run did not execute full models set"
fi
pass "non-MR run (schedule/tag/local) executes full suite"

# 11. FORMAL_CHANGED_ONLY=1 with MR IID but unresolvable git baseline: fails closed.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID=42 CI_MERGE_REQUEST_EVENT_TYPE="" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "unresolvable MR baseline exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "unresolvable MR baseline did not fall back to full suite"
fi
pass "unresolvable MR baseline fails closed to full suite"

# 12. MR git diff resolution via stubbed git (works in alpine:3.21 without git,
#     and exercises shallow-clone git fetch + fetch-failure fallback).
base_sha="aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
glog=$home/git.log
cat > "$home/bin/git" << 'EOF'
#!/bin/sh
[ -n "${STUB_GIT_LOG:-}" ] && printf '%s\n' "$*" >> "$STUB_GIT_LOG"
case "$1" in
    cat-file)
        [ "${STUB_GIT_HAVE_BASE:-1}" = "1" ] && exit 0 || exit 1
        ;;
    fetch)
        [ "${STUB_GIT_FETCH_OK:-1}" = "1" ] && exit 0 || exit 1
        ;;
    -c)
        shift 2
        [ "$1" = diff ] || exit 1
        printf '%s\n' "${STUB_GIT_DIFF:-}"
        exit 0
        ;;
    diff)
        printf '%s\n' "${STUB_GIT_DIFF:-}"
        exit 0
        ;;
esac
exit 1
EOF
chmod +x "$home/bin/git"

# 12a. merged_result with shallow checkout (cat-file misses -> fetches base -> diffs).
: > "$tlog"
: > "$qlog"
: > "$glog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID=99 \
    CI_MERGE_REQUEST_EVENT_TYPE=merged_result \
    CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$base_sha" \
    STUB_GIT_HAVE_BASE=0 STUB_GIT_FETCH_OK=1 \
    STUB_GIT_DIFF="vauchi-core/verification/reciprocity.spthy" \
    STUB_GIT_LOG="$glog" STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "shallow merged_result MR run exited $status: $out"
grep -qF "fetch -q --no-tags --depth=1 origin $base_sha" "$glog" ||
    fail "shallow merged_result did not fetch missing baseline"
grep -qF -- "-c core.quotepath=false diff --no-renames --name-only $base_sha HEAD" "$glog" ||
    fail "merged_result did not disable quotepath or diff against target branch SHA"
grep -qF 'reciprocity.spthy' "$tlog" || fail "merged_result did not run reciprocity.spthy"
if grep -qF 'qr_exchange.spthy' "$tlog"; then
    fail "merged_result ran unchanged qr_exchange.spthy"
fi
[ ! -s "$qlog" ] || fail "merged_result ran Quint when only reciprocity.spthy changed"
pass "shallow merged_result fetches baseline and filters to changed model"

# 12b. detached (CI_MERGE_REQUEST_DIFF_BASE_SHA) and merge_train (CI_MERGE_REQUEST_TARGET_BRANCH_SHA).
: > "$tlog"
: > "$qlog"
: > "$glog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID=100 \
    CI_MERGE_REQUEST_EVENT_TYPE=detached \
    CI_MERGE_REQUEST_DIFF_BASE_SHA="$base_sha" \
    STUB_GIT_HAVE_BASE=1 \
    STUB_GIT_DIFF="vauchi-core/verification/reciprocity.spthy" \
    STUB_GIT_LOG="$glog" STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "detached MR run exited $status: $out"
grep -qF -- "-c core.quotepath=false diff --no-renames --name-only $base_sha HEAD" "$glog" ||
    fail "detached MR did not diff against CI_MERGE_REQUEST_DIFF_BASE_SHA"
grep -qF 'reciprocity.spthy' "$tlog" || fail "detached MR run did not run reciprocity.spthy"
if grep -qF 'qr_exchange.spthy' "$tlog"; then
    fail "detached MR run ran unchanged qr_exchange.spthy"
fi
: > "$tlog"
: > "$qlog"
: > "$glog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID=101 \
    CI_MERGE_REQUEST_EVENT_TYPE=merge_train \
    CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$base_sha" \
    STUB_GIT_HAVE_BASE=1 \
    STUB_GIT_DIFF="vauchi-core/verification/reciprocity.spthy" \
    STUB_GIT_LOG="$glog" STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "merge_train MR run exited $status: $out"
grep -qF 'reciprocity.spthy' "$tlog" || fail "merge_train MR run did not run reciprocity.spthy"
if grep -qF 'qr_exchange.spthy' "$tlog"; then
    fail "merge_train MR run ran unchanged qr_exchange.spthy"
fi
pass "detached and merge_train MR runs filter to changed model"

# 12c. Shallow git fetch failure fails closed to full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 CI_MERGE_REQUEST_IID=102 \
    CI_MERGE_REQUEST_EVENT_TYPE=merged_result \
    CI_MERGE_REQUEST_TARGET_BRANCH_SHA="$base_sha" \
    STUB_GIT_HAVE_BASE=0 STUB_GIT_FETCH_OK=0 \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "failed baseline fetch exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "failed baseline fetch did not fall back to full suite"
fi
pass "failed baseline fetch fails closed to full suite"

# 12d. New unregistered .spthy file on disk fails loud even alongside a
#      ci/formal-verification.sh change (never hidden by full-suite fallback).
unreg=$home/unreg-fixture
mkdir -p "$unreg/ci" "$unreg/vauchi-core/verification" "$unreg/vauchi-app/verification"
cp "$script" "$unreg/ci/formal-verification.sh"
printf 'theory unregistered begin end\n' > "$unreg/vauchi-core/verification/unregistered.spthy"
status=0
out=$(cd "$unreg" && FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="ci/formal-verification.sh
vauchi-core/verification/unregistered.spthy" \
    sh ci/formal-verification.sh 2>&1) || status=$?
[ "$status" != 0 ] || fail "unregistered .spthy model was silently skipped"
printf '%s\n' "$out" | grep -qF 'not registered' ||
    fail "unregistered .spthy failure did not explain registration"
pass "unregistered .spthy model fails loud even alongside harness change"

# 12e. Empty .checks.sh fails loud (never succeeds with zero prover runs).
empty_fix=$home/empty-check-fixture
mkdir -p "$empty_fix/ci" "$empty_fix/vauchi-core/verification" "$empty_fix/vauchi-app/verification"
cp "$script" "$empty_fix/ci/formal-verification.sh"
cp vauchi-core/verification/mailbox_token.spthy "$empty_fix/vauchi-core/verification/"
: > "$empty_fix/vauchi-core/verification/mailbox_token.checks.sh"
status=0
out=$(cd "$empty_fix" && FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/mailbox_token.checks.sh" \
    sh ci/formal-verification.sh 2>&1) || status=$?
[ "$status" != 0 ] || fail "empty .checks.sh succeeded without running any proof"
printf '%s\n' "$out" | grep -qF 'ran no prover checks' ||
    fail "empty .checks.sh failure did not report zero prover checks"
pass "empty .checks.sh fails loud"

# 12f. Empty FORMAL_CHANGED_FILES="" on schedule/tag still runs full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(CI_PIPELINE_SOURCE=schedule FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_ONLY=1 FORMAL_CHANGED_FILES="" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "schedule with empty FORMAL_CHANGED_FILES exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "schedule with empty FORMAL_CHANGED_FILES did not run full suite"
fi
pass "empty FORMAL_CHANGED_FILES on schedule runs full suite"

# 12g. Quoted path or nested orphan .checks.sh fails closed to full suite.
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES='"vauchi-core/verification/r\303\251sum\303\251.inc"' \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "quoted path exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "quoted path did not fall back to full suite"
fi
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/helpers/shared.checks.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "nested verification helper exited $status"
if ! grep -qF 'qr_exchange.spthy' "$tlog" || ! grep -qF 'device_link_machines.qnt' "$qlog"; then
    fail "nested verification file did not fall back to full suite"
fi
pass "quoted paths and nested verification files fail closed to full suite"

# 12h. Parallel multistage lane prints AFTER its sibling model (proving it ran
#      in the background lane, not sequentially before device_link.spthy).
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-core/verification/multistage_exchange.spthy
vauchi-core/verification/device_link.spthy" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "filtered multistage + device_link exited $status"
if ! grep -qF 'multistage_exchange.spthy' "$tlog" || ! grep -qF 'device_link.spthy' "$tlog"; then
    fail "filtered multistage + device_link missed a selected model"
fi
if grep -qF 'qr_exchange.spthy' "$tlog"; then
    fail "filtered multistage + device_link ran unchanged qr_exchange.spthy"
fi
lane_line=$(printf '%s\n' "$out" | grep -nF -- 'multistage_exchange.spthy --prove=a_waiting_phone_saves_only_after_the_holders_yes -DREBIND:' | head -1 | cut -d: -f1)
sibling_line=$(printf '%s\n' "$out" | grep -nF -- 'device_link.spthy -DHONEST_RELAY -DNO_CODE_CHECK:' | head -1 | cut -d: -f1)
if [ -z "$lane_line" ] || [ -z "$sibling_line" ] || [ "$lane_line" -le "$sibling_line" ]; then
    fail "multistage_exchange did not run in the background lane beside device_link (lane=$lane_line sibling=$sibling_line)"
fi
pass "filtered multistage + sibling model uses background lane and skips others"

# 12i. A model in both sets runs its traces and sentinels in `models` and its
#      sampled invariants in `extended`, each once (private#1098).
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-app/verification/identity_moves.checks.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "identity_moves in the models set exited $status"
grep -qF -- '--match=^sentinel_' "$qlog" || fail "the models set did not check the identity-move sentinels"
grep -qF -- '--match=^row1_' "$qlog" || fail "the models set did not run the identity-move traces"
if grep -qF -- '--invariant=text_invariants' "$qlog"; then
    fail "the models set sampled the identity-move invariants, which belong to the extended set"
fi
: > "$qlog"
status=0
out=$(FORMAL_SET=extended FORMAL_HOME="$home" \
    FORMAL_CHANGED_FILES="vauchi-app/verification/identity_moves.checks.sh" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "identity_moves in the extended set exited $status"
[ "$(grep -c -- '--invariant=text_invariants' "$qlog")" = 1 ] ||
    fail "the extended set did not sample the identity-move invariants exactly once"
if grep -qF -- '--match=' "$qlog"; then
    fail "the extended set ran identity-move traces the models set already runs"
fi
pass "identity_moves runs its traces in models and its sampled invariants in extended"

# 13. .gitlab-ci.yml enables FORMAL_CHANGED_ONLY on both models jobs.
job_block() {
    awk -v job="$1" '
        $0 == job ":" { in_job = 1; next }
        in_job && /^[^[:space:]#]/ { exit }
        in_job { print }
    ' "$ci_config"
}
models_jobs="test:formal-models-tamarin test:formal-models-quint"
for job in $models_jobs; do
    job_block "$job" | grep -q 'FORMAL_CHANGED_ONLY:.*"1"' ||
        fail "$job in $ci_config must set FORMAL_CHANGED_ONLY: \"1\""
done
pass ".gitlab-ci.yml sets FORMAL_CHANGED_ONLY on both models jobs"

# 14. The models jobs split the set by prover (vauchi/private#1597): each
#     job's own script line, run with the stubs as on a schedule, makes
#     prover calls that together are the calls of the whole models set,
#     none of them in two jobs.
full_calls=$home/full.calls
jobs_calls=$home/jobs.calls
: > "$tlog"
: > "$qlog"
status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" \
    STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
    sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "the whole models set exited $status"
{ sed 's/^/tamarin /' "$tlog"; sed 's/^/quint /' "$qlog"; } | sort > "$full_calls"
: > "$jobs_calls"
for job in $models_jobs; do
    line=$(job_block "$job" | sed -n 's/^    - \(FORMAL_SET=.* sh ci\/formal-verification\.sh\)$/\1/p')
    if [ -z "$line" ]; then
        fail "$job has no formal-verification script line"
        continue
    fi
    : > "$tlog"
    : > "$qlog"
    status=0
    out=$(FORMAL_HOME="$home" STUB_TAMARIN_LOG="$tlog" STUB_QUINT_LOG="$qlog" \
        sh -c "$line" 2>&1) || status=$?
    [ "$status" = 0 ] || fail "$job's script line exited $status"
    [ -s "$tlog" ] || [ -s "$qlog" ] || fail "$job ran no prover"
    { sed 's/^/tamarin /' "$tlog"; sed 's/^/quint /' "$qlog"; } >> "$jobs_calls"
done
sort -o "$jobs_calls" "$jobs_calls"
if [ ! -s "$full_calls" ] || ! cmp -s "$full_calls" "$jobs_calls"; then
    fail "the models jobs' prover calls are not the whole set's, each once ($(uniq -d "$jobs_calls" | wc -l) run twice, $(comm -23 "$full_calls" "$jobs_calls" | wc -l) missing, $(comm -13 "$full_calls" "$jobs_calls" | wc -l) extra)"
fi
pass "the two models jobs run the whole models set between them, each check once"

if [ "$failures" -gt 0 ]; then
    echo "$failures check(s) failed" >&2
    exit 1
fi
echo "PASS: changed-only formal model filtering verified"
