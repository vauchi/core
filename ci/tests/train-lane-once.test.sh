#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: GPL-3.0-or-later
#
# build:tests, test:e2e-smoke and test:e2e-tui-journey took the
# cold-rebuild-tree lane one by one, so a pipeline queued for it three
# times, and a merge request ran all three twice: in its own merged_result
# pipeline and again as a merge train car. Merge requests took 74 to 130
# minutes for 36 to 55 minutes of jobs (vauchi/private#1467). Now:
#
# - the three run in a merge request's train car only, not in its
#   merged_result (or detached) pipeline; main and schedules still run
#   build:tests, tags none of them;
# - a job that needs one of them, without `optional: true`, runs only
#   where that job runs, or GitLab refuses the pipeline;
# - of the three, build:tests alone takes the build lane, so a pipeline
#   waits there once. The e2e jobs wait in a second lane,
#   e2e-tree-${CI_MERGE_REQUEST_EVENT_TYPE}, and inside a pipeline
#   test:e2e-smoke follows build:tests and test:e2e-tui-journey follows
#   both (optional needs, as neither always runs). At most one build and
#   one e2e compile of each pipeline kind run at a time: concurrent cold
#   compiles took 57 to 60 min against 25 solo. The journeys' kept relay
#   binaries (save_cache in ci/e2e-tui-journey.sh) rely on that lane too;
# - no job names a resource group after a pipeline or job id: GitLab
#   keeps every resource group it creates, one per pipeline for ever.
#
# The chain's cost, which the needs keep: a needed job that fails skips
# the job needing it, so where fail-fast is off a failed test:e2e-smoke
# leaves no test:e2e-tui-journey verdict. Its exit 3 is an allowed
# failure (allow_failure: exit_codes, pinned by e2e-smoke.test.sh) and
# counts as passed, so the journeys still run after it.
#
# validate:content-contracts holds the lane as well, in the merge request
# pipelines that change a content parser; it is not one of the three.
#
# The rules are evaluated for each pipeline kind, as GitLab does: the
# first rule whose `if:` holds decides, `when: never` excludes. Known
# forms: `if:` with &&, ==, !=, =~ and a bare variable; `when:`;
# `!reference [.x, rules]`; `extends:`, the last template that has the key
# winning. `changes:` counts as matched, the case in which the jobs start.
# A vauchi/scripts template named .validation-* is read as one merge
# request rule with `changes:`, its shape at the pinned ref. Any other
# form (`||`, a flow-style need) fails the test instead of guessing.
#
# Usage: ci/tests/train-lane-once.test.sh [ci-config...]
#        (from the core repo root; defaults to Core's pipeline files)

set -eu
set -f

if [ "$#" -eq 0 ]; then
    set +f
    set -- .gitlab-ci.yml ci/*.yml
    set -f
fi

lane_jobs="build:tests test:e2e-smoke test:e2e-tui-journey"
# shellcheck disable=SC2016 # GitLab expands it, not this shell
shared_lane='cold-rebuild-tree-${CI_MERGE_REQUEST_EVENT_TYPE}'
# shellcheck disable=SC2016 # GitLab expands it, not this shell
e2e_lane='e2e-tree-${CI_MERGE_REQUEST_EVENT_TYPE}'
kinds="merged_result detached merge_train main tag schedule"

failures=0
pass() { echo "PASS: $1"; }
fail() {
    echo "FAIL: $1" >&2
    failures=$((failures + 1))
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
prog=$work/rules.awk
cat > "$prog" <<'AWK'
function indent(s) { match(s, /^ */); return RLENGTH }
function trim(s) { sub(/^[[:space:]]+/, "", s); sub(/[[:space:]]+$/, "", s); return s }

# The lines of a job's top-level `key:` section into S[1..n]; an inline
# value into SV. Returns n, or -1 when the job has no such key.
function section(job, key,    i, n, l, on, ind) {
    n = 0; SV = ""; on = 0
    for (i = 1; i <= nlines[job]; i++) {
        l = text[job, i]
        if (l ~ /^[[:space:]]*(#.*)?$/) continue
        ind = indent(l)
        if (ind < 2) break
        if (ind == 2) {
            if (on) break
            if (index(l, "  " key ":") == 1) {
                on = 1
                SV = substr(l, length(key) + 4)
                sub(/[[:space:]]#.*$/, "", SV)
                SV = trim(SV)
            }
            continue
        }
        if (on) S[++n] = l
    }
    return on ? n : -1
}

function extends_of(job, E,    n, i, m, k, v, parts) {
    m = 0
    n = section(job, "extends")
    if (n < 0) return 0
    v = SV
    if (v != "") {
        gsub(/[][]/, "", v)
        k = split(v, parts, ",")
        for (i = 1; i <= k; i++) E[++m] = trim(parts[i])
    }
    for (i = 1; i <= n; i++) {
        v = S[i]
        if (v ~ /^ *- /) { sub(/^ *- */, "", v); E[++m] = trim(v) }
    }
    return m
}

# Appends the job's effective rules to R_if/R_when; 0 when it has none.
function add_rules(job,    n, i, l, v, L, E, m, j, ref) {
    if (!(job in known)) {
        if (job ~ /^\.validation-/) {
            nrules++
            R_if[nrules] = "$CI_PIPELINE_SOURCE == \"merge_request_event\""
            R_when[nrules] = ""
            return 1
        }
        return 0
    }
    n = section(job, "rules")
    if (n < 0) {
        m = extends_of(job, E)
        for (j = m; j >= 1; j--) if (add_rules(E[j])) return 1
        return 0
    }
    for (i = 1; i <= n; i++) L[i] = S[i]
    for (i = 1; i <= n; i++) {
        l = L[i]
        if (l ~ /^    - /) {
            if (l ~ /!reference/) {
                ref = l
                sub(/^[^[]*\[ */, "", ref)
                sub(/ *,.*$/, "", ref)
                if (!add_rules(ref)) unsupported = "a reference to " ref " without rules"
                continue
            }
            nrules++
            R_if[nrules] = ""
            R_when[nrules] = ""
            sub(/^    - /, "      ", l)
        }
        if (l ~ /^      if:/) { v = l; sub(/^ *if: */, "", v); R_if[nrules] = trim(v) }
        else if (l ~ /^      when:/) { v = l; sub(/^ *when: */, "", v); R_when[nrules] = trim(v) }
    }
    return 1
}

function val(t) {
    t = trim(t)
    if (t ~ /^\$/) {
        sub(/^\$\{?/, "", t)
        sub(/\}$/, "", t)
        return (t in env) ? env[t] : ""
    }
    if (t ~ /^".*"$/ || t ~ /^'.*'$/) return substr(t, 2, length(t) - 2)
    return t
}

function atom(a,    p, re) {
    a = trim(a)
    if ((p = index(a, "=~")) > 0) {
        re = trim(substr(a, p + 2))
        sub(/^\//, "", re)
        sub(/\/$/, "", re)
        gsub(/\\d/, "[0-9]", re)
        return val(substr(a, 1, p - 1)) ~ re
    }
    if ((p = index(a, "!=")) > 0) return val(substr(a, 1, p - 1)) != val(substr(a, p + 2))
    if ((p = index(a, "==")) > 0) return val(substr(a, 1, p - 1)) == val(substr(a, p + 2))
    return val(a) != ""
}

function holds(expr,    parts, k, i) {
    if (expr == "") return 1
    if (index(expr, "||") > 0) { unsupported = "`||` in " expr; return 0 }
    k = split(expr, parts, /&&/)
    for (i = 1; i <= k; i++) if (!atom(parts[i])) return 0
    return 1
}

# Prints "<job> hard|optional <needed job>" for each need; 0 when none.
function print_needs(job,    n, i, l, v, L, E, m, j, cur, opt) {
    if (!(job in known)) return 0
    n = section(job, "needs")
    if (n < 0) {
        m = extends_of(job, E)
        for (j = m; j >= 1; j--) if (print_needs(E[j])) return 1
        return 0
    }
    for (i = 1; i <= n; i++) L[i] = S[i]
    cur = ""
    for (i = 1; i <= n; i++) {
        l = L[i]
        if (l ~ /^    - /) {
            if (cur != "") print who, (opt ? "optional" : "hard"), cur
            v = l
            sub(/^    - */, "", v)
            if (v ~ /^\{/) print who, "unsupported", v
            sub(/^job: */, "", v)
            cur = trim(v)
            opt = 0
        } else if (l ~ /^      optional: *true/) {
            opt = 1
        }
    }
    if (cur != "") print who, (opt ? "optional" : "hard"), cur
    return 1
}

function lane_of(job,    n, E, m, j, r) {
    if (!(job in known)) return ""
    n = section(job, "resource_group")
    if (n >= 0) return SV
    m = extends_of(job, E)
    for (j = m; j >= 1; j--) if ((r = lane_of(E[j])) != "") return r
    return ""
}

/^[^[:space:]#][^[:space:]]*:[[:space:]]*(#.*)?$/ {
    cur = $0
    sub(/:[[:space:]]*(#.*)?$/, "", cur)
    known[cur] = 1
    nlines[cur] = 0
    order[++njobs] = cur
    next
}
/^[^[:space:]#]/ { cur = ""; next }
cur != "" { text[cur, ++nlines[cur]] = $0 }

END {
    k = split(envs, kv, " ")
    for (i = 1; i <= k; i++) { p = index(kv[i], "="); env[substr(kv[i], 1, p - 1)] = substr(kv[i], p + 1) }
    if (mode == "needs") {
        for (i = 1; i <= njobs; i++) {
            who = order[i]
            if (who !~ /^\./) print_needs(who)
        }
        exit
    }
    if (!(job in known)) { print "missing"; exit }
    if (mode == "lane") { print lane_of(job); exit }
    nrules = 0
    if (!add_rules(job)) { print "yes"; exit }
    verdict = "no"
    for (i = 1; i <= nrules; i++) {
        if (holds(R_if[i])) { verdict = (R_when[i] == "never") ? "no" : "yes"; break }
    }
    if (unsupported != "") verdict = "unsupported: " unsupported
    print verdict
}
AWK

env_of() {
    case $1 in
        merged_result | detached | merge_train)
            echo "CI_PIPELINE_SOURCE=merge_request_event CI_MERGE_REQUEST_EVENT_TYPE=$1 CI_MERGE_REQUEST_IID=7 CI_DEFAULT_BRANCH=main CI_MERGE_REQUEST_TARGET_BRANCH_NAME=main" ;;
        main) echo "CI_PIPELINE_SOURCE=push CI_COMMIT_BRANCH=main CI_DEFAULT_BRANCH=main" ;;
        tag) echo "CI_PIPELINE_SOURCE=push CI_COMMIT_TAG=v1.2.3 CI_DEFAULT_BRANCH=main" ;;
        schedule) echo "CI_PIPELINE_SOURCE=schedule CI_COMMIT_BRANCH=main CI_DEFAULT_BRANCH=main" ;;
    esac
}

configs="$*"
ask() { # mode job kind
    # shellcheck disable=SC2086 # file names without spaces, globbing is off
    awk -v mode="$1" -v job="$2" -v envs="$(env_of "$3")" -f "$prog" $configs
}

# ── where the three run ──────────────────────────────────────────────
expect_runs() { # job, then kind=yes|no pairs
    e_job=$1
    shift
    for e_pair in "$@"; do
        e_kind=${e_pair%%=*}
        e_want=${e_pair#*=}
        e_got=$(ask runs "$e_job" "$e_kind")
        if [ "$e_got" = "$e_want" ]; then
            pass "$e_job in a $e_kind pipeline: $e_want"
        else
            fail "$e_job in a $e_kind pipeline must be '$e_want', is '$e_got'"
        fi
    done
}
expect_runs build:tests merged_result=no detached=no merge_train=yes main=yes tag=no schedule=yes
expect_runs test:e2e-smoke merged_result=no detached=no merge_train=yes main=no tag=no schedule=no
expect_runs test:e2e-tui-journey merged_result=no detached=no merge_train=yes main=no tag=no schedule=no
# Its need on build:tests is optional and it compiles vauchi-app's tests
# where the archive is missing: in a merge request's own pipeline that is
# a compile outside the lane (core!2493, job 18530294745: 415 s). In the
# car it runs build:tests' archive; main and tags keep their rules.
expect_runs check:journey-fixtures merged_result=no detached=no merge_train=yes main=yes tag=yes schedule=yes
# vauchi-app's suite runs in the car only, as do the other archive jobs on
# .validation-rust. The notice-core leg runs in no tag pipeline either: a
# tag build carries notice-core since vauchi/private#1568, but the leg runs
# the archive build:tests makes, and build:tests also builds dev-logging,
# which the dev-build guard refuses there (private#794, #1473).
expect_runs test:app merged_result=no detached=no merge_train=yes main=no tag=no schedule=no
expect_runs test:app-notice-core merged_result=no detached=no merge_train=yes main=no tag=no schedule=no

# ── nothing waits on a job its pipeline does not have ────────────────
ask needs - main > "$work/needs"
if grep -q ' unsupported ' "$work/needs"; then
    fail "a need this test cannot read: $(grep ' unsupported ' "$work/needs" | head -1)"
fi
checked=0
while read -r n_job n_kind n_target; do
    case " $lane_jobs " in *" $n_target "*) ;; *) continue ;; esac
    [ "$n_kind" = hard ] || continue
    for kind in $kinds; do
        n_runs=$(ask runs "$n_job" "$kind")
        [ "$n_runs" = no ] && continue
        checked=$((checked + 1))
        t_runs=$(ask runs "$n_target" "$kind")
        if [ "$t_runs" != yes ]; then
            fail "$n_job ($n_runs) needs $n_target, which a $kind pipeline does not run ($t_runs): GitLab refuses the pipeline"
        fi
    done
done < "$work/needs"
if [ "$checked" -gt 0 ]; then
    pass "$checked pipeline kind(s) of the jobs needing the three hold what they need"
else
    fail "no job needing build:tests runs anywhere; is the parse broken?"
fi

# ── every car job runs in the car ────────────────────────────────────
# The guard only takes pipelines away. A job left with the guard as its
# only rule runs nowhere, and a test job that never runs passes every
# check above. So the three, every job with a hard need on build:tests
# and every job that names the guard must run in a merge_train pipeline.
# shellcheck disable=SC2086 # file names without spaces, globbing is off
guarded=$(awk '
    /^[^[:space:]#][^[:space:]]*:[[:space:]]*(#.*)?$/ { job = $0; sub(/:[[:space:]]*(#.*)?$/, "", job); next }
    /^[^[:space:]#]/ { job = "" }
    job != "" && job !~ /^\./ && /!reference *\[ *\.merge-train-car-only *, *rules *\]/ { print job }
' $configs)
dependents=$(awk '$2 == "hard" && $3 == "build:tests" { print $1 }' "$work/needs")
car_count=0
# shellcheck disable=SC2086 # job names hold no spaces, globbing is off
for job in $(printf '%s\n' $lane_jobs $dependents $guarded | sort -u); do
    car_count=$((car_count + 1))
    got=$(ask runs "$job" merge_train)
    if [ "$got" = yes ]; then
        pass "$job runs in a merge_train pipeline"
    else
        fail "$job does not run in a merge_train pipeline ($got): no rule after the car-only guard lets it in, so it runs in no merge request pipeline at all"
    fi
done
[ "$car_count" -gt 3 ] || fail "only $car_count car job(s) found; is the parse broken?"

# ── one lane per pipeline ────────────────────────────────────────────
for job in $lane_jobs; do
    lane=$(ask lane "$job" main)
    if [ "$job" = build:tests ]; then
        if [ "$lane" = "$shared_lane" ]; then pass "build:tests takes the lane"; else fail "build:tests' resource group is '$lane', not the lane"; fi
        continue
    fi
    case "$lane" in
        "$e2e_lane") pass "$job waits in the e2e lane" ;;
        "$shared_lane") fail "$job takes the build lane itself, a second wait in one pipeline" ;;
        *)
            if [ "$job" = test:e2e-tui-journey ]; then
                fail "test:e2e-tui-journey holds '$lane', not the e2e lane $e2e_lane: journeys of different cars run at once, and save_cache in ci/e2e-tui-journey.sh, which replaces the shared E2E_PINNED_BIN_CACHE directory (rm -rf, then mv), nests one job's copy inside another's"
            else
                fail "$job holds '$lane', not the e2e lane $e2e_lane: e2e compiles of different cars overlap without bound"
            fi
            ;;
    esac
    if grep -q "^$job [a-z]* build:tests\$" "$work/needs"; then
        pass "$job waits for build:tests"
    else
        fail "$job does not wait for build:tests, so it builds alongside it"
    fi
done
if grep -q '^test:e2e-tui-journey optional test:e2e-smoke$' "$work/needs"; then
    pass "test:e2e-tui-journey waits for test:e2e-smoke where both run"
else
    fail "test:e2e-tui-journey does not wait for test:e2e-smoke (optionally, as smoke does not always run), so the two e2e builds run at once"
fi
# shellcheck disable=SC2086 # file names without spaces, globbing is off
id_groups=$(awk '
    /^[[:space:]]*#/ { next }
    /^[[:space:]]+resource_group:.*CI_(PIPELINE|JOB)_[A-Z]*ID/ { print FILENAME ": " $0 }
' $configs)
if [ -z "$id_groups" ]; then
    pass "no resource group is named after a pipeline or job id"
else
    fail "a resource group per pipeline or job, which GitLab never removes: $id_groups"
fi
for kind in $kinds; do
    takers=""
    for job in $lane_jobs; do
        [ "$(ask runs "$job" "$kind")" = yes ] && [ "$(ask lane "$job" "$kind")" = "$shared_lane" ] && takers="$takers $job"
    done
    # shellcheck disable=SC2086 # counts the job names, globbing is off
    set -- $takers
    if [ "$#" -le 1 ]; then
        pass "a $kind pipeline takes the lane at most once ($#)"
    else
        fail "a $kind pipeline takes the lane $# times:$takers"
    fi
done

if [ "$failures" -gt 0 ]; then
    echo "$failures check(s) failed" >&2
    exit 1
fi
echo "PASS: the lane jobs run once per merge request, in its train car, and take the lane once"
