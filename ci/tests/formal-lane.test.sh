#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# ci/formal-verification.sh runs the multi-stage exchange model beside the
# other models so the job fits its hour (vauchi/private#1296). A lane in
# the background can fail unseen: its exit status is not the script's, and
# its output goes to a file. This runs the `models` set with stub provers
# and checks that
#
# - the lane's runs are printed, after the last model of the set;
# - a multi-stage run that misses its verdict fails the script, names the
#   lemma, and does so only after the other models ran;
# - the identity-move sentinels are checked in every instance, and a
#   sentinel trace that passes outside its instance, or fails in it, fails
#   the script.
#
# The stubs give every lemma both verdicts, so only the script's own flow
# is under test; no prover is started. The Quint stub is
# formal-quint-stub.sh.
#
# Usage: ci/tests/formal-lane.test.sh [formal-script]
#        (from the core repo root)

set -eu

script=${1:-ci/formal-verification.sh}
failures=0
fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

home=$(mktemp -d)
trap 'rm -rf "$home"' EXIT
mkdir -p "$home/bin" "$home/node/bin" "$home/jre/bin" "$home/quint/node_modules/.bin"

cat > "$home/bin/tamarin-prover" << 'EOF'
#!/bin/sh
for arg in "$@"; do
    case "$arg" in *.spthy) model=$arg ;; esac
done
case "$model" in
    *"${STUB_MODEL_WITHOUT_VERDICTS:-none}") exit 0 ;;
    *"${STUB_MODEL_NOT_WELLFORMED:-none}") echo "  Derivation checks timed out." ;;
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

last_of_the_lane='multistage_exchange.spthy --prove=a_waiting_phone_saves_only_after_the_holders_yes -DREBIND:'
last_of_the_set='device_link_machines.qnt before_808 run no_device_registered_for_a_failed_joiner:'
line_of() {
    printf '%s\n' "$2" | grep -nF -- "$1" | head -1 | cut -d: -f1
}

status=0
out=$(FORMAL_SET=models FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "the models set with every verdict met exits $status, not 0"
lane_line=$(line_of "$last_of_the_lane" "$out")
set_line=$(line_of "$last_of_the_set" "$out")
if [ -z "$lane_line" ] || [ -z "$set_line" ]; then
    fail "the output lacks the lane's last run or the set's last model"
elif [ "$lane_line" -lt "$set_line" ]; then
    fail "the multi-stage runs are printed before the other models finished: they did not run beside them"
fi
printf '%s\n' "$out" | grep -qF 'formal verification OK (models)' ||
    fail "a passing run does not end with its OK line"
sentinel_checks=$(grep -c '^identity_moves_sentinels ' vauchi-app/verification/identity_moves.checks.sh) || true
sentinel_lines=$(printf '%s\n' "$out" | grep -cE '^identity_moves\.qnt [a-z_]+ sentinels: ') || true
[ "$sentinel_checks" -gt 1 ] && [ "$sentinel_lines" = "$sentinel_checks" ] ||
    fail "the identity-move sentinels were checked in $sentinel_lines instances, not the $sentinel_checks the checks file names"

status=0
out=$(STUB_MODEL_WITHOUT_VERDICTS=multistage_exchange.spthy FORMAL_SET=models \
    FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a multi-stage run without its verdict leaves the script at exit 0"
printf '%s\n' "$out" | grep -qF 'FAIL: Tamarin lemma executable is not verified' ||
    fail "the failed multi-stage lemma is not named"
printf '%s\n' "$out" | grep -qF -- "$last_of_the_set" ||
    fail "the other models did not run before the lane's failure was taken"
if printf '%s\n' "$out" | grep -qF 'formal verification OK'; then
    fail "a failed lane still prints the OK line"
fi

# A verdict printed beside a timed-out derivation check fails the run of a
# model held to its wellformedness (private#1486 review).
status=0
out=$(STUB_MODEL_NOT_WELLFORMED=own_device_directions.spthy FORMAL_SET=models \
    FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a verdict beside a timed-out derivation check leaves the script at exit 0"
printf '%s\n' "$out" | grep -qF 'FAIL: vauchi-core/verification/own_device_directions.spthy is not wellformed' ||
    fail "the model that is not wellformed is not named"

# The Tamarin job runs the lane too (vauchi/private#1597): beside the other
# Tamarin models, printed after the last of them, its failure the job's.
last_of_tamarin='link_exchange.spthy -DCODE_IN_LINK:'
status=0
out=$(FORMAL_SET=models FORMAL_PROVER=tamarin FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" = 0 ] || fail "the Tamarin models with every verdict met exit $status, not 0"
lane_line=$(line_of "$last_of_the_lane" "$out")
set_line=$(line_of "$last_of_tamarin" "$out")
if [ -z "$lane_line" ] || [ -z "$set_line" ] || [ "$lane_line" -lt "$set_line" ]; then
    fail "the Tamarin job does not print the lane after its last model (lane=$lane_line last=$set_line)"
fi
printf '%s\n' "$out" | grep -qF 'formal verification OK (models, tamarin)' ||
    fail "a passing Tamarin job does not end with its OK line"
status=0
out=$(STUB_MODEL_WITHOUT_VERDICTS=multistage_exchange.spthy FORMAL_SET=models \
    FORMAL_PROVER=tamarin FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a multi-stage run without its verdict leaves the Tamarin job at exit 0"
printf '%s\n' "$out" | grep -qF 'FAIL: Tamarin lemma executable is not verified' ||
    fail "the Tamarin job does not name the failed multi-stage lemma"

# A sentinel trace's verdict depends on the instance: it passes only in its
# own. One that passes everywhere, or fails in its own instance, fails the
# run and names the instance (private#1098).
status=0
out=$(STUB_QUINT_ONLY_PASSES=sentinel_retired_key_accepted_again FORMAL_SET=models \
    FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a sentinel trace that passes outside its instance leaves the script at exit 0"
printf '%s\n' "$out" | grep -qF 'FAIL: identity_moves.qnt sentinel traces in as_specified are not exactly its own' ||
    fail "the instance where a foreign sentinel trace passed is not named"
status=0
out=$(STUB_QUINT_ONLY_FAILS=sentinel_last_arrival_wins FORMAL_SET=models \
    FORMAL_HOME="$home" sh "$script" 2>&1) || status=$?
[ "$status" != 0 ] || fail "a sentinel trace that fails in its own instance leaves the script at exit 0"
printf '%s\n' "$out" | grep -qF 'FAIL: identity_moves.qnt sentinel traces in last_arrival_wins are not exactly its own' ||
    fail "the instance whose own sentinel trace failed is not named"

if [ "$failures" -gt 0 ]; then
    echo "$failures check(s) failed" >&2
    exit 1
fi
echo "PASS: the multi-stage lane is printed after the set and its failure fails the script"
