#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The hosts' reset for a profile the notice rollback guard refuses is built
# only with the dev-only notice-core feature (vauchi/private#1492), so one
# platform and one cabi test archive must build it: test:dev-logging runs
# both. The app's cohort arms are built only with it too (vauchi/private#1375),
# so one vauchi-app archive builds it, and test:app-notice-core runs that
# archive (vauchi/private#1473). They are built in build:tests, which must
# run in no tag pipeline, as notice-core implies dev-build and a tag build
# refuses that (private#794).
#
# Run with no argument, it checks .gitlab-ci.yml and that each fixture in
# ci/tests/fixtures/notice-core-hosts/ fails for the reason its case
# names. `--check <ci-config>` checks one file.
#
# What it cannot see, by design (it reads one YAML file as text, it does
# not run GitLab):
# - a job renamed from build:tests or test:app-notice-core: the check then
#   fails as missing, but whether test:dev-logging still runs the host
#   archives is not checked
# - test:app-notice-core's rules, which come from the included
#   .validation-rust: ci/tests/train-lane-once.test.sh pins where it runs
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

# Whether a script line is `command` itself: after the list dash and an
# opening quote, it begins with it, so an echo of its text does not count.
runs() { # script lines, command
    printf '%s\n' "$1" | awk -v cmd="$2" -v q="'" '
        {
            line = $0
            sub(/^[[:space:]]*/, "", line)
            if (substr(line, 1, 1) == "-") { line = substr(line, 2); sub(/^[[:space:]]*/, "", line) }
            if (substr(line, 1, 1) == "\"" || substr(line, 1, 1) == q) line = substr(line, 2)
            if (index(line, cmd) == 1) found = 1
        }
        END { exit !found }
    '
}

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
    expect build:tests 'cargo nextest archive -p vauchi-app --features test-kdf,network-http,testing,notice-core --archive-file "$ARCHIVE_DIR/app-notice-core.tar.zst"' \
        'the app notice-core archive builds notice-core'
    expect test:app-notice-core 'cargo nextest run $NEXTEST_ARCHIVE_ARGS --archive-file "$ARCHIVE_DIR"/app-notice-core.tar.zst' \
        'test:app-notice-core runs the app notice-core archive'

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

# Each fixture must fail, with the line its case names.
caught() { # fixture, expected FAIL line
    if out=$(check "$fixtures/$1.yml"); then
        echo "FAIL: $1.yml passed; the check cannot see what it guards"
        status=1
    elif printf '%s\n' "$out" | grep -q -F -x -e "$2"; then
        echo "ok: $1.yml is caught: $2"
    else
        echo "FAIL: $1.yml failed without '$2':"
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
caught app-archive-removed 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-commented 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-echoed 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-in-tag-job 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-tag-rule 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-indented-rules 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-not-run 'FAIL: test:app-notice-core runs the app notice-core archive'

exit "$status"
