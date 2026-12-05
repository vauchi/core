// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Every key-agreement, relay and forward-secrecy assertion the Gherkin
//! steps lean on fails when the behaviour it names is missing (CC-27): each
//! test breaks the one property an assertion names and expects that
//! assertion's own message.

mod common;

use common::assert_refuses_with;
use vauchi_core::crypto::padding;
use vauchi_core_testkit::scenarios::secure_channel::SecureChannel;

fn sent() -> SecureChannel {
    let mut channel = SecureChannel::established();
    channel.send_the_update();
    channel
}

fn exchanged() -> SecureChannel {
    let mut channel = SecureChannel::established();
    channel.exchange_multiple_updates();
    channel
}

// @internal
#[test]
fn a_channel_made_by_two_dh_satisfies_the_key_agreement_assertions() {
    let mut channel = SecureChannel::established();

    channel.assert_both_sides_hold_one_secret();
    channel.assert_secret_unique_to_the_two_of_them();
    channel.assert_secret_unpredictable_to_observers();
}

// @internal
#[test]
fn sides_that_derived_different_secrets_are_refused() {
    let mut channel = SecureChannel::established();
    channel.bob_derives_another_secret();

    assert_refuses_with(
        || channel.assert_both_sides_hold_one_secret(),
        "the two sides derived different secrets",
    );
}

// @internal
#[test]
fn a_secret_a_third_party_or_an_observer_can_derive_is_refused() {
    let mut channel = SecureChannel::established();
    channel.bobs_key_is_everyones();

    assert_refuses_with(
        || channel.assert_secret_unique_to_the_two_of_them(),
        "a third party answering Alice's offer derives the secret",
    );
    assert_refuses_with(
        || channel.assert_secret_unpredictable_to_observers(),
        "an observer with a key of their own derives the secret as Bob",
    );
}

// @internal
#[test]
fn a_sent_update_satisfies_the_relay_assertions() {
    let mut channel = sent();

    channel.assert_update_opens_only_under_the_shared_secret();
    channel.assert_relay_sees_only_an_encrypted_blob();
    channel.assert_no_plaintext_leaves_the_device();
}

// @internal
#[test]
fn an_update_bob_cannot_open_is_not_under_the_shared_secret() {
    let mut channel = sent();
    channel.bob_ratchets_under_another_secret();

    assert_refuses_with(
        || channel.assert_update_opens_only_under_the_shared_secret(),
        "Bob cannot open the update under the shared secret",
    );
}

// @internal
#[test]
fn a_blob_that_is_the_update_padded_or_not_is_refused() {
    let mut as_it_is = SecureChannel::established();
    let update = as_it_is.the_update();
    as_it_is.send_the_update_with_ciphertext(update);
    assert_refuses_with(
        || as_it_is.assert_relay_sees_only_an_encrypted_blob(),
        "the blob is the update itself",
    );

    let mut padded = SecureChannel::established();
    let update = padded.the_update();
    padded.send_the_update_with_ciphertext(padding::pad(&update));
    assert_refuses_with(
        || padded.assert_relay_sees_only_an_encrypted_blob(),
        "the blob unpads to the update",
    );

    let another_card = {
        let mut card = vauchi_core::ContactCard::new("Someone Else");
        card.add_field(vauchi_core::contact_card::ContactField::new(
            vauchi_core::contact_card::FieldType::Email,
            "email",
            "else@mail.test",
            0,
        ))
        .unwrap();
        serde_json::to_vec(&card).unwrap()
    };
    let mut readable = SecureChannel::established();
    readable.send_the_update_with_ciphertext(padding::pad(&another_card));
    assert_refuses_with(
        || readable.assert_relay_sees_only_an_encrypted_blob(),
        "the blob unpads to a card",
    );
}

// @internal
#[test]
fn a_blob_bob_cannot_open_or_a_stranger_can_is_refused() {
    let mut garbage = SecureChannel::established();
    garbage.send_the_update_with_ciphertext(vec![0x5a; 200]);
    assert_refuses_with(
        || garbage.assert_relay_sees_only_an_encrypted_blob(),
        "Bob's ratchet cannot open the blob",
    );

    let mut open_to_a_stranger = SecureChannel::established();
    open_to_a_stranger.send_the_update();
    open_to_a_stranger.a_stranger_holds_bobs_ratchet();
    assert_refuses_with(
        || open_to_a_stranger.assert_relay_sees_only_an_encrypted_blob(),
        "a stranger's ratchet opens the blob",
    );
}

// @internal
#[test]
fn plaintext_in_what_leaves_the_device_is_named() {
    let mut in_the_blob = SecureChannel::established();
    let update = in_the_blob.the_update();
    in_the_blob.send_the_update_with_ciphertext(update);
    assert_refuses_with(
        || in_the_blob.assert_no_plaintext_leaves_the_device(),
        "leaves the device in plaintext in the ciphertext",
    );

    let mut in_the_header = SecureChannel::established();
    in_the_header.send_the_update_under_a_ratchet_key_that_spells_the_name();
    assert_refuses_with(
        || in_the_header.assert_no_plaintext_leaves_the_device(),
        "the name leaves the device in plaintext in the ratchet key",
    );
}

// @internal
#[test]
fn an_exchange_satisfies_the_forward_secrecy_assertions() {
    let mut channel = exchanged();

    channel.assert_keys_ratchet_forward_after_each_exchange();
    channel.assert_compromised_future_key_reveals_no_past_message();
    channel.assert_compromised_past_key_reveals_no_future_message();
}

// @internal
#[test]
fn states_that_stand_still_or_keys_that_never_change_are_refused() {
    let mut still = exchanged();
    still.states_stand_still();
    assert_refuses_with(
        || still.assert_keys_ratchet_forward_after_each_exchange(),
        "ratchet state did not change after an exchange",
    );

    let mut one_key = exchanged();
    one_key.alice_keeps_one_ratchet_key();
    assert_refuses_with(
        || one_key.assert_keys_ratchet_forward_after_each_exchange(),
        "Alice's ratchet key never changed across the exchange",
    );

    let fresh = SecureChannel::established();
    let mut unrecorded = fresh;
    assert_refuses_with(
        || unrecorded.assert_keys_ratchet_forward_after_each_exchange(),
        "state was not recorded after each exchange",
    );
}

// @internal
#[test]
fn a_present_state_that_opens_a_past_message_is_refused() {
    let mut channel = exchanged();
    channel.bob_is_rolled_back();

    assert_refuses_with(
        || channel.assert_compromised_future_key_reveals_no_past_message(),
        "a thief of Bob's present state opened a past message",
    );

    let nothing_received = SecureChannel::established();
    assert_refuses_with(
        || nothing_received.assert_compromised_future_key_reveals_no_past_message(),
        "received nothing to protect",
    );
}

// @internal
#[test]
fn a_copied_state_that_never_stops_opening_is_refused() {
    let mut channel = exchanged();
    channel.thief_reads_everything();

    assert_refuses_with(
        || channel.assert_compromised_past_key_reveals_no_future_message(),
        "the copied state still opens a message sent after the owner made a new key",
    );

    let mut never_opened = exchanged();
    never_opened.thief_never_reads();
    assert_refuses_with(
        || never_opened.assert_compromised_past_key_reveals_no_future_message(),
        "the copied state does not open the message under the key it held",
    );
}
