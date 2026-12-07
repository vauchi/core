# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/card_update.spthy.
# Sourced by ci/formal-verification.sh.

# Card updates (#757): the signature binds the recipient, and the version
# floor stops a relay that only reorders from rolling a card back.
tamarin_expect "vauchi-core/verification/card_update.spthy" verified "" \
    executable update_comes_from_the_sender_for_this_recipient \
    each_update_is_applied_once changes_stay_secret
tamarin_expect "vauchi-core/verification/card_update.spthy" falsified "-DNO_RECIPIENT_BINDING" \
    update_comes_from_the_sender_for_this_recipient
tamarin_expect "vauchi-core/verification/card_update.spthy" falsified "-DNO_VERSION_FLOOR" \
    no_rollback
# One lemma per run: the other lemmas are not what these flags are for.
# The nonce check has no control that removes it (the model's header says
# why); the second line is a witness that a double application is
# reachable at all, an exists-trace lemma that must be verified.
tamarin_lemma_expect "vauchi-core/verification/card_update.spthy" changes_stay_secret \
    falsified "-DPLAINTEXT_UPDATES"
tamarin_lemma_expect "vauchi-core/verification/card_update.spthy" \
    a_leaked_sender_key_applies_one_update_twice verified "-DSENDER_KEY_LEAKS"
