# shellcheck shell=sh
# SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
# SPDX-License-Identifier: AGPL-3.0-or-later
#
# Formal checks for vauchi-core/verification/reciprocity.spthy.
# Sourced by ci/formal-verification.sh.

# Reciprocity confirmation: signature and asymmetric tokens each stop a
# reflected confirmation; only the signature covers a leaked shared key.
tamarin_expect "vauchi-core/verification/reciprocity.spthy" verified "" \
    executable confirmed_means_the_peer_confirmed \
    a_leaked_shared_key_also_needs_the_identity_key
tamarin_expect "vauchi-core/verification/reciprocity.spthy" falsified "-DNO_SIGNATURE" \
    a_leaked_shared_key_also_needs_the_identity_key
tamarin_expect "vauchi-core/verification/reciprocity.spthy" falsified "-DNO_SIGNATURE -DSYMMETRIC_TOKENS" \
    confirmed_means_the_peer_confirmed
