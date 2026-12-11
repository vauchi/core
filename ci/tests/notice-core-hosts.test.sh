#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The hosts' reset for a profile the notice rollback guard refuses is built
# only with the notice-core feature (vauchi/private#1492), so one platform
# and one cabi test archive must build it: test:dev-logging runs both. The
# app's cohort arms are built only with it too (vauchi/private#1375): build:tests
# archives vauchi-app's whole suite once, with notice-core named, and
# test:app is the one job that runs all of it, so each cohort test runs once
# (vauchi/private#1473, #1568). check:journey-fixtures runs named fixture
# tests from the same archive through ci/journey-fixture-tests.sh; each of
# that script's runs must name its tests with -E. The archives are built in
# build:tests, which must run in no tag pipeline: its cabi and platform
# archives also build dev-logging, which implies dev-build, and a tag build
# refuses that (private#794).
#
# A release build carries the cohort path (vauchi/private#1568, SC-81). The
# rules for the defaults of vauchi-app, vauchi-cabi and vauchi-platform, and
# which features count as not for release, are in
# ci/tests/release-features.py, which follows the feature graph through all
# four manifests, as cargo does.
#
# Run with no argument, it checks .gitlab-ci.yml, the manifests and
# ci/journey-fixture-tests.sh, and that each fixture in
# ci/tests/fixtures/notice-core-hosts/ fails for the reason its case names:
# a .yml fixture is a CI config, a .sh fixture a journey script, a directory
# holds manifests that replace the real ones. `--check <ci-config>` checks
# one CI config.
#
# What it cannot see, by design (it reads one YAML file and one script as
# text and the manifests as TOML; it does not run GitLab or cargo):
# - a release script or job that passes --no-default-features or its own
#   feature list to vauchi-cabi or vauchi-platform
# - a job renamed from build:tests or test:app: the check then fails as
#   missing, but whether test:dev-logging still runs the host archives is
#   not checked
# - test:app's rules, which come from the included .validation-rust:
#   ci/tests/train-lane-once.test.sh pins where it runs
# - a test command in an included file, or one that does not begin its
#   script line (inside `$(...)`, after `&&`, in an `if` or a `- |` block's
#   later shell): only .gitlab-ci.yml's own jobs are read, line by line
# - a whole-suite run that a nextest filter other than -E, --filterset,
#   --filter-expr or a `--` list narrows, or one through another script
#   than ci/journey-fixture-tests.sh. An archive whose package is a
#   variable is refused; a run whose archive is a variable counts as a
#   run of the suite
# - a leg weakened on purpose (`--no-run`, `--no-tests=pass`, `--lib`,
#   `|| true`, `allow_failure:`, the archive overwritten, a second producer
#   in another job, the command folded behind `echo`): this guards against
#   a leg lost by accident, and whoever edits one on purpose can edit it
# - rules or script from an included file or an extends: template: rules
#   are refused as unverifiable, a script there is not read and fails the
#   archive check
# - a variable expanded into the command or its features, and shell in the
#   script that skips the command (an if, an exit before it)
# - workflow: rules and a rule's changes: or exists:, which only narrow
#   when a job runs
#
# Usage: ci/tests/notice-core-hosts.test.sh [--check ci-config]
#        (from the core repo root)

set -eu
fixtures=ci/tests/fixtures/notice-core-hosts

# The lines of top-level `job` in `config`, up to the next top-level key.
job_block() { # config, job
    awk -v job="$2" '
        $0 == job ":" { in_job = 1; next }
        in_job && /^[^[:space:]#]/ { exit }
        in_job { print }
    ' "$1"
}

# The uncommented lines of a job's `key:` section, up to its next key,
# with what follows a ` #` dropped: what GitLab runs or reads of it.
section() { # job lines, key
    printf '%s\n' "$1" | awk -v key="$2" '
        $0 ~ "^  " key ":" { inside = 1; next }
        inside && /^  [^ #-]/ { exit }
        inside && /^[[:space:]]*#/ { next }
        inside { sub(/[[:space:]]+#.*$/, ""); print }
    '
}

# A job's rules with their items moved to four spaces, where tag_rules
# reads them: YAML takes them at any indent deeper than `rules:`, or at
# its own, and the shallowest list item of the section is a rule.
rules_of() { # config, job
    section "$(job_block "$1" "$2")" rules | awk '
        { line[NR] = $0 }
        /^ *- / { match($0, /^ */); if (min == "" || RLENGTH < min) min = RLENGTH }
        END {
            shift = (min == "" ? 0 : 4 - min)
            for (i = 1; i <= NR; i++) {
                l = line[i]
                for (k = 0; k < shift; k++) l = " " l
                for (k = 0; k < -shift && substr(l, 1, 1) == " "; k++) l = substr(l, 2)
                print l
            }
        }
    '
}

# build:tests' rules with every `!reference [.x, rules]` replaced by the
# rules of `.x` in this file, as GitLab does, up to its 10 levels. Fails,
# naming why, when GitLab would take rules this file does not show.
resolved_rules() { # config
    rr_text=$(rules_of "$1" build:tests)
    if [ -z "$rr_text" ]; then
        echo "it has none of its own"
        return 1
    fi
    rr_depth=0
    while printf '%s\n' "$rr_text" | grep -q '!reference'; do
        rr_depth=$((rr_depth + 1))
        if [ "$rr_depth" -gt 10 ]; then
            echo "its references nest deeper than GitLab follows"
            return 1
        fi
        rr_next=""
        while IFS= read -r rr_line; do
            case "$rr_line" in
            *'!reference'*)
                rr_name=$(printf '%s\n' "$rr_line" |
                    sed -n 's/^ *- *!reference *\[ *\([.A-Za-z0-9_:-]*\) *, *rules *\] *$/\1/p')
                if [ -z "$rr_name" ]; then
                    echo "a reference is not to a template's rules"
                    return 1
                fi
                rr_rules=$(rules_of "$1" "$rr_name")
                if [ -z "$rr_rules" ]; then
                    echo "$rr_name is not in this file"
                    return 1
                fi
                rr_next="$rr_next
$rr_rules"
                ;;
            *)
                rr_next="$rr_next
$rr_line"
                ;;
            esac
        done <<RULES
$rr_text
RULES
        rr_text=$rr_next
    done
    printf '%s\n' "$rr_text"
}

# The rules a tag pipeline can meet. A rule runs in none when it is
# `when: never`, or its `if:` holds only in a merge request pipeline or on
# a named branch, with no `||` and no CI_COMMIT_TAG. CI_COMMIT_BRANCH is
# empty in a tag pipeline, so it names a branch only when compared with
# $CI_DEFAULT_BRANCH or a non-empty double-quoted literal.
tag_rules() { # rules
    printf '%s\n' "$1" | awk '
        function judge() {
            if (item == "") return
            if (!never && (cond ~ /\|\|/ || cond ~ /CI_COMMIT_TAG/ ||
                !(cond ~ /\$CI_PIPELINE_SOURCE == "merge_request_event"/ ||
                  cond ~ /\$CI_COMMIT_BRANCH == (\$CI_DEFAULT_BRANCH([^A-Za-z0-9_]|$)|"[^"]+")/)))
                print item
            item = ""
        }
        /^[[:space:]]*$/ { next }
        {
            match($0, /^ */)
            if ($0 ~ /^ *- / && RLENGTH <= 4) { judge(); item = $0; never = 0; cond = "" }
            if ($0 ~ /(^|[ -])if:/) { cond = $0; sub(/.*if:/, "", cond) }
            if ($0 ~ /when: *never/) never = 1
        }
        END { judge() }
    '
}

# The script lines as the shell runs them: after the list dash and an
# opening quote, so an echo of a command's text does not begin with it.
commands() { # script lines
    printf '%s\n' "$1" | awk -v q="'" '
        {
            line = $0
            sub(/^[[:space:]]*/, "", line)
            if (substr(line, 1, 1) == "-") { line = substr(line, 2); sub(/^[[:space:]]*/, "", line) }
            if (substr(line, 1, 1) == "\"" || substr(line, 1, 1) == q) line = substr(line, 2)
            print line
        }
    '
}

# Whether a script line is `command` itself.
runs() { # script lines, command
    commands "$1" | awk -v cmd="$2" 'index($0, cmd) == 1 { found = 1 } END { exit !found }'
}

# The names of the top-level jobs and templates in `config`.
jobs_of() { # config
    awk '/^[^[:space:]#][^[:space:]]*:[[:space:]]*$/ { sub(/:[[:space:]]*$/, ""); print }' "$1"
}

# One line per cargo test command that begins a script line of `job`:
# `job verb packages archive whole filtered`. verb is archive (cargo
# nextest archive) or run (cargo nextest run, cargo test); packages are the
# -p/--package values joined by commas, `*` for none (the workspace);
# archive is the --archive-file name without its quotes and $ARCHIVE_DIR/,
# `-` for none; whole is 0 when --test, --lib, --bin, --doc, --example,
# --bench or --no-run narrows the command; filtered is 1 when -E,
# --filterset, --filter-expr or a `--` filter names tests.
test_commands() { # config, job
    commands "$(section "$(job_block "$1" "$2")" script)" | awk -v job="$2" -v q="'" '
        function strip(s) {
            gsub(/"/, "", s)
            gsub(q, "", s)
            sub(/^[$][{]?ARCHIVE_DIR[}]?\//, "", s)
            return s
        }
        {
            n = split($0, w, /[[:space:]]+/)
            if (w[1] != "cargo") next
            if (w[2] == "nextest" && (w[3] == "archive" || w[3] == "run")) { verb = w[3]; i = 4 }
            else if (w[2] == "test") { verb = "run"; i = 3 }
            else next
            pkgs = ""; file = "-"; whole = 1; filtered = 0
            for (; i <= n; i++) {
                t = w[i]
                if (t == "-p" || t == "--package") { i++; pkgs = pkgs "," strip(w[i]); continue }
                if (t ~ /^-p./) { pkgs = pkgs "," strip(substr(t, 3)); continue }
                if (t ~ /^--package=/) { pkgs = pkgs "," strip(substr(t, 11)); continue }
                if (t == "--archive-file") { i++; file = strip(w[i]); continue }
                if (t ~ /^--archive-file=/) { file = strip(substr(t, 16)); continue }
                if (t ~ /^--(test|lib|bin|doc|example|bench|no-run)(=|$)/) whole = 0
                if (t == "-E" || t == "--" || t ~ /^--(filterset|filter-expr)(=|$)/) filtered = 1
            }
            print job, verb, (pkgs == "" ? "*" : substr(pkgs, 2)), file, whole, filtered
        }
    '
}

app_run='cargo nextest run $NEXTEST_ARCHIVE_ARGS --archive-file "$ARCHIVE_DIR"/app.tar.zst'

check() { # ci-config
    config=$1
    failed=0
    expect() { # job, command, what it shows
        if runs "$(section "$(job_block "$config" "$1")" script)" "$2"; then
            echo "ok: $3"
        else
            echo "FAIL: $3"
            failed=1
        fi
    }

    expect build:tests 'cargo nextest archive -p vauchi-cabi --features vauchi-cabi/dev-logging,vauchi-cabi/notice-core ' \
        'the cabi dev-logging archive builds notice-core'
    expect build:tests 'cargo nextest archive -p vauchi-platform --features vauchi-platform/dev-logging,vauchi-platform/notice-core ' \
        'the platform dev-logging archive builds notice-core'
    expect build:tests 'cargo nextest archive -p vauchi-app --features test-kdf,network-http,testing,notice-core --archive-file "$ARCHIVE_DIR/app.tar.zst"' \
        'the app archive builds notice-core'
    expect test:app "$app_run" 'test:app runs the app archive'

    # vauchi-app's whole suite is archived once and run once, in test:app;
    # a filtered run names tests and does not count (vauchi/private#1568).
    tests=$(for job in $(jobs_of "$config"); do test_commands "$config" "$job"; done)
    unnamed=$(printf '%s\n' "$tests" | awk '$2 == "archive" && $3 ~ /[$]/ { printf " %s", $1 }')
    if [ -z "$unnamed" ]; then
        echo "ok: every test archive names its package literally"
    else
        echo "FAIL: every test archive names its package literally:$unnamed"
        failed=1
    fi
    suites=$(printf '%s\n' "$tests" | awk '$2 == "archive" && $5 == 1 && ("," $3 ",") ~ /,(vauchi-app|[*]),/')
    if [ "$(printf '%s\n' "$suites" | awk 'NF { n++ } END { print n + 0 }')" -eq 1 ] &&
        [ "$(printf '%s\n' "$suites" | awk '{ print $1 }')" = build:tests ]; then
        echo "ok: build:tests archives vauchi-app's suite once"
    else
        echo "FAIL: build:tests archives vauchi-app's suite once"
        failed=1
    fi
    whole_runs=$(printf '%s\n' "$tests" | awk -v archives=" $(printf '%s\n' "$suites" | awk '{ printf "%s ", $4 }')" '
        $2 != "run" || $5 == 0 || $6 == 1 { next }
        $4 == "-" && ("," $3 ",") ~ /,(vauchi-app|[*]),/ { printf " %s", $1; next }
        $4 != "-" && (index(archives, " " $4 " ") || $4 ~ /[$]/) { printf " %s", $1 }
    ')
    if [ "$whole_runs" = " test:app" ]; then
        echo "ok: vauchi-app's whole suite runs once, in test:app"
    else
        echo "FAIL: vauchi-app's whole suite runs once, in test:app:${whole_runs:- none}"
        failed=1
    fi

    if ! rules=$(resolved_rules "$config"); then
        echo "FAIL: build:tests rules cannot be verified: $rules"
        failed=1
    elif [ -n "$(tag_rules "$rules")" ]; then
        echo "FAIL: build:tests may run in a tag pipeline"
        tag_rules "$rules"
        failed=1
    else
        echo "ok: build:tests runs in no tag pipeline"
    fi
    return "$failed"
}

# The release builds' features, resolved through the four manifests by
# ci/tests/release-features.py; each argument `crate=file` replaces one.
check_manifests() { # [crate=manifest ...]
    python3 ci/tests/release-features.py . "$@"
}

# check:journey-fixtures runs tests from test:app's archive through
# ci/journey-fixture-tests.sh. Each of the script's runs must name its tests
# with -E: then the job runs those fixture tests, not the suite again.
check_journey() { # script
    if ! grep -q 'app\.tar\.zst' "$1" || ! grep -q '^run[[:space:]]' "$1"; then
        echo "FAIL: check:journey-fixtures runs only named tests from the app archive: no run of it in $1"
        return 1
    fi
    unnamed=$(awk '/^run([[:space:]]|$)/ && !/[[:space:]]-E[[:space:]]/ { printf " %d", NR }' "$1")
    if [ -z "$unnamed" ]; then
        echo "ok: check:journey-fixtures runs only named tests from the app archive"
    else
        echo "FAIL: check:journey-fixtures runs only named tests from the app archive"
        echo "  a run without -E at line(s)$unnamed of $1"
        return 1
    fi
}

if [ "${1:-}" = "--check" ]; then
    check "${2:?a CI config to check}"
    exit $?
fi

status=0
if check .gitlab-ci.yml; then
    echo "=== .gitlab-ci.yml: pass"
else
    echo "FAIL: .gitlab-ci.yml does not hold what the notice-core tests need"
    status=1
fi
if check_manifests; then
    echo "=== manifests: pass"
else
    echo "FAIL: the manifests do not let a release build carry the cohort path"
    status=1
fi
if check_journey ci/journey-fixture-tests.sh; then
    echo "=== ci/journey-fixture-tests.sh: pass"
else
    status=1
fi

# A fixture directory replaces the manifests it holds, a .sh fixture
# ci/journey-fixture-tests.sh, a .yml fixture .gitlab-ci.yml.
check_fixture() { # fixture
    if [ -d "$fixtures/$1" ]; then
        # shellcheck disable=SC2046 # fixture paths hold no spaces
        check_manifests $(for crate in vauchi-app vauchi-cabi vauchi-platform; do
            if [ -f "$fixtures/$1/$crate.toml" ]; then echo "$crate=$fixtures/$1/$crate.toml"; fi
        done)
    elif [ -f "$fixtures/$1.sh" ]; then
        check_journey "$fixtures/$1.sh"
    else
        check "$fixtures/$1.yml"
    fi
}

# Each fixture must fail, with the line its case names.
caught() { # fixture, expected FAIL line
    if [ -d "$fixtures/$1" ]; then
        label="$1/"
    elif [ -f "$fixtures/$1.sh" ]; then
        label="$1.sh"
    else
        label="$1.yml"
    fi
    if out=$(check_fixture "$1"); then
        echo "FAIL: $label passed; the check cannot see what it guards"
        status=1
    elif printf '%s\n' "$out" | grep -q -F -x -e "$2"; then
        echo "ok: $label is caught: $2"
    else
        echo "FAIL: $label failed without '$2':"
        printf '%s\n' "$out"
        status=1
    fi
}

caught commented-archives 'FAIL: the cabi dev-logging archive builds notice-core'
caught commented-archives 'FAIL: the platform dev-logging archive builds notice-core'
caught tag-reference 'FAIL: build:tests may run in a tag pipeline'
caught outside-reference 'FAIL: build:tests rules cannot be verified: .from-an-include is not in this file'
caught inherited-rules 'FAIL: build:tests rules cannot be verified: it has none of its own'
caught rule-without-if 'FAIL: build:tests may run in a tag pipeline'
caught empty-branch 'FAIL: build:tests may run in a tag pipeline'
caught echoed-archives 'FAIL: the cabi dev-logging archive builds notice-core'
caught echoed-archives 'FAIL: the platform dev-logging archive builds notice-core'
caught app-archive-removed 'FAIL: the app archive builds notice-core'
caught app-archive-removed "FAIL: build:tests archives vauchi-app's suite once"
caught app-archive-commented 'FAIL: the app archive builds notice-core'
caught app-archive-echoed 'FAIL: the app archive builds notice-core'
caught app-archive-in-tag-job 'FAIL: the app archive builds notice-core'
caught app-archive-tag-rule 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-indented-rules 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-not-run 'FAIL: test:app runs the app archive'
caught app-archive-not-run "FAIL: vauchi-app's whole suite runs once, in test:app: none"
caught app-suite-twice "FAIL: build:tests archives vauchi-app's suite once"
caught app-suite-twice "FAIL: vauchi-app's whole suite runs once, in test:app: test:app test:app-notice-core"
caught app-archive-run-twice "FAIL: vauchi-app's whole suite runs once, in test:app: test:app test:app-notice-core"
caught dev-only-cohort "FAIL: vauchi-app's default builds the cohort runtime"
caught dev-only-cohort "FAIL: vauchi-cabi's default builds the cohort runtime"
caught dev-only-cohort "FAIL: vauchi-platform's default builds the cohort runtime"
caught dev-features-released "FAIL: vauchi-app's dev-local-content implies dev-build"
caught dev-features-released "FAIL: vauchi-cabi's dev-logging implies dev-build"
caught dev-features-released "FAIL: vauchi-platform's dev-logging implies dev-build"
# The critics' cases of vauchi/private#1568.
caught dev-build-through-feature "FAIL: vauchi-app's default reaches no dev-build"
caught dev-build-through-feature "FAIL: vauchi-cabi's default reaches no dev-build"
caught dev-build-through-app "FAIL: vauchi-cabi's default reaches no dev-build"
caught dev-build-in-default "FAIL: vauchi-app's default reaches no dev-build"
caught test-feature-in-default "FAIL: vauchi-platform's default turns on only release features: vauchi-core/test-kdf vauchi-platform/test-kdf"
caught cohort-without-http "FAIL: vauchi-app's default builds the cohort runtime"
caught app-run-twice-in-job "FAIL: vauchi-app's whole suite runs once, in test:app: test:app test:app"
caught app-suite-package-spelling "FAIL: build:tests archives vauchi-app's suite once"
caught app-suite-package-spelling "FAIL: vauchi-app's whole suite runs once, in test:app: test:app-again test:app"
caught app-suite-variable 'FAIL: every test archive names its package literally: build:tests'
caught journey-unfiltered 'FAIL: check:journey-fixtures runs only named tests from the app archive'

exit "$status"
