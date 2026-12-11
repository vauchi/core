#!/bin/sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
#
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# The hosts' reset for a profile the notice rollback guard refuses is built
# only with the notice-core feature (vauchi/private#1492), so one platform
# and one cabi test archive must build it: test:dev-logging runs both. The
# app's cohort arms are built only with it too (vauchi/private#1375), so one
# vauchi-app archive builds it, and test:app-notice-core runs that archive
# (vauchi/private#1473). They are built in build:tests, which must run in no
# tag pipeline: its cabi and platform archives also build dev-logging,
# which implies dev-build, and a tag build refuses that (private#794).
#
# A release build carries the cohort path (vauchi/private#1568, SC-81):
# release bindings build vauchi-cabi and vauchi-platform with their default
# features (scripts/build-bindings.sh, ci/package.yml), a build without
# notice-core refuses every sync, and a tag build refuses dev-build. So the
# manifests must hold that notice-core implies no dev-build, that vauchi-app
# turns it on by default for the Rust shells that build it with its default
# features, that both binding crates turn it on by default as well (they
# take vauchi-app without its defaults), and that dev-logging and
# dev-local-content still imply dev-build.
#
# Run with no argument, it checks .gitlab-ci.yml and the manifests, and
# that each fixture in ci/tests/fixtures/notice-core-hosts/ fails for the
# reason its case names: a .yml fixture is a CI config, a directory holds
# the feature tables of the manifests it replaces. `--check <ci-config>`
# checks one CI config.
#
# What it cannot see, by design (it reads one YAML file and three
# manifests as text, it does not run GitLab or cargo):
# - a release script or job that passes --no-default-features or its own
#   feature list to vauchi-cabi or vauchi-platform
# - a feature array written with single quotes or across a comment line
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

# The value of feature `name` in a manifest's [features] table, joined onto
# one line with comments dropped: `a = ["b", "c"]` gives ` ["b", "c"]`.
# Empty when the table has no such feature.
feature() { # manifest, name
    awk -v name="$2" '
        /^[[:space:]]*\[/ { inside = ($0 ~ /^[[:space:]]*\[features\][[:space:]]*(#.*)?$/); next }
        !inside { next }
        { sub(/[[:space:]]*#.*$/, "") }
        value == "" && index($0, name) == 1 && substr($0, length(name) + 1) ~ /^[[:space:]]*=/ {
            value = substr($0, index($0, "=") + 1)
            if (value ~ /\]/) { print value; exit }
            next
        }
        value != "" { value = value " " $0; if ($0 ~ /\]/) { print value; exit } }
    ' "$1"
}

lists() { # manifest, feature, item
    feature "$1" "$2" | grep -q -F "\"$3\""
}

builds_cohort_in_release() { # vauchi-app manifest
    lists "$1" notice-core vauchi-core/notice-core && ! lists "$1" notice-core dev-build
}

cohort_by_default() { # binding crate manifest
    lists "$1" default notice-core && lists "$1" notice-core vauchi-app/notice-core
}

check_manifests() { # vauchi-app, vauchi-cabi, vauchi-platform manifests
    m_failed=0
    holds() { # what it shows, then the command that shows it
        m_what=$1
        shift
        if "$@"; then
            echo "ok: $m_what"
        else
            echo "FAIL: $m_what"
            m_failed=1
        fi
    }

    holds "vauchi-app's notice-core builds the core's and implies no dev-build" \
        builds_cohort_in_release "$1"
    holds 'vauchi-app turns notice-core on by default' lists "$1" default notice-core
    holds 'vauchi-cabi turns notice-core on by default' cohort_by_default "$2"
    holds 'vauchi-platform turns notice-core on by default' cohort_by_default "$3"
    holds "vauchi-app's dev-local-content implies dev-build" \
        lists "$1" dev-local-content dev-build
    holds "vauchi-cabi's dev-logging implies dev-build" \
        lists "$2" dev-logging vauchi-app/dev-build
    holds "vauchi-platform's dev-logging implies dev-build" \
        lists "$3" dev-logging vauchi-app/dev-build
    return "$m_failed"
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
if check_manifests vauchi-app/Cargo.toml vauchi-cabi/Cargo.toml vauchi-platform/Cargo.toml; then
    echo "=== manifests: pass"
else
    echo "FAIL: the manifests do not let a release build carry the cohort path"
    status=1
fi

# A manifest fixture's own file for `crate`, or the real manifest.
manifest_of() { # fixture directory, crate
    if [ -f "$fixtures/$1/$2.toml" ]; then
        echo "$fixtures/$1/$2.toml"
    else
        echo "$2/Cargo.toml"
    fi
}

check_fixture() { # fixture
    if [ -d "$fixtures/$1" ]; then
        check_manifests "$(manifest_of "$1" vauchi-app)" \
            "$(manifest_of "$1" vauchi-cabi)" "$(manifest_of "$1" vauchi-platform)"
    else
        check "$fixtures/$1.yml"
    fi
}

# Each fixture must fail, with the line its case names.
caught() { # fixture, expected FAIL line
    if [ -d "$fixtures/$1" ]; then label="$1/"; else label="$1.yml"; fi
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
caught app-archive-removed 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-commented 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-echoed 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-in-tag-job 'FAIL: the app notice-core archive builds notice-core'
caught app-archive-tag-rule 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-indented-rules 'FAIL: build:tests may run in a tag pipeline'
caught app-archive-not-run 'FAIL: test:app-notice-core runs the app notice-core archive'
caught dev-only-cohort "FAIL: vauchi-app's notice-core builds the core's and implies no dev-build"
caught dev-only-cohort 'FAIL: vauchi-app turns notice-core on by default'
caught dev-only-cohort 'FAIL: vauchi-cabi turns notice-core on by default'
caught dev-only-cohort 'FAIL: vauchi-platform turns notice-core on by default'
caught dev-features-released "FAIL: vauchi-app's dev-local-content implies dev-build"
caught dev-features-released "FAIL: vauchi-cabi's dev-logging implies dev-build"
caught dev-features-released "FAIL: vauchi-platform's dev-logging implies dev-build"

exit "$status"
