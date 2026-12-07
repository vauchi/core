// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device notice direction key schedule, paired refresh/opening signatures,
//! and companion signature addresses verified against independently Python-computed
//! vectors (`vauchi/private#1486` slice 4b).

use sha2::{Digest, Sha256};
use vauchi_core::crypto::{SigningKeyPair, X25519KeyPair};
use vauchi_core::notice::keys::{
    Epoch, Label, key_id, open_as_receiver, open_as_sender, opening_address, own_device_seed_epoch,
    own_opening_signature_address, own_refresh_signature_address, proof_tag, refresh_address,
};
use vauchi_core::notice::own_pairing::{OwnOpeningTranscript, OwnRefreshTranscript};
use vauchi_core::notice::record::Record;
use vauchi_core::notice::seal::{NOTICE_BYTES, open, seal};

fn load_vectors() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../fixtures/test-vectors/notice-own-device-vectors-v1.json"
    ))
    .expect("own-device notice vectors JSON")
}

fn hex_array<const N: usize>(field: &serde_json::Value) -> [u8; N] {
    hex::decode(field.as_str().expect("hex field"))
        .expect("valid hex")
        .try_into()
        .expect("expected byte length")
}

fn hex_vec(field: &serde_json::Value) -> Vec<u8> {
    hex::decode(field.as_str().expect("hex field")).expect("valid hex")
}

fn verify_epoch(actual: &mut Epoch, expected: &serde_json::Value) {
    assert_eq!(actual.root(), &hex_array::<32>(&expected["root"]));
    assert_eq!(actual.record_key(), &hex_array::<32>(&expected["record"]));
    assert_eq!(actual.control_key(), &hex_array::<32>(&expected["control"]));
    assert_eq!(actual.opening_key(), &hex_array::<32>(&expected["opening"]));
    assert_eq!(actual.proof_key(), &hex_array::<32>(&expected["proof"]));
    assert_eq!(actual.id(), hex_array::<16>(&expected["epoch_id"]));
    assert_eq!(
        actual.take_notice_chain().map(|k| *k),
        Some(hex_array::<32>(&expected["notice"]))
    );
}

struct VectorContext {
    identity_public: [u8; 32],
    sender_device_id: [u8; 32],
    receiver_device_id: [u8; 32],
    s_exchange: X25519KeyPair,
    r_exchange: X25519KeyPair,
    s_signing: SigningKeyPair,
    r_signing: SigningKeyPair,
    r_refresh: X25519KeyPair,
    s_ephemeral: X25519KeyPair,
    label: Label,
    dh: [u8; 32],
    seed: Epoch,
    week: u32,
    attempt: u8,
    refresh_number: u32,
    send_again: bool,
}

fn build_context(v: &serde_json::Value) -> VectorContext {
    let inp = &v["inputs"];
    let identity_public = hex_array::<32>(&inp["identity_public"]);
    let sender_device_id = hex_array::<32>(&inp["sender_device_id"]);
    let receiver_device_id = hex_array::<32>(&inp["receiver_device_id"]);
    let s_exchange = X25519KeyPair::from_bytes(hex_array::<32>(&inp["s_exchange_private"]));
    let r_exchange = X25519KeyPair::from_bytes(hex_array::<32>(&inp["r_exchange_private"]));
    let s_signing = SigningKeyPair::from_seed(&hex_array::<32>(&inp["s_signing_seed"]));
    let r_signing = SigningKeyPair::from_seed(&hex_array::<32>(&inp["r_signing_seed"]));
    let r_refresh = X25519KeyPair::from_bytes(hex_array::<32>(&inp["r_refresh_private"]));
    let s_ephemeral = X25519KeyPair::from_bytes(hex_array::<32>(&inp["s_ephemeral_private"]));

    let dh = *s_exchange
        .diffie_hellman(r_exchange.public_key())
        .expect("contributory DH");
    let label = Label::new(s_exchange.public_key(), r_exchange.public_key());
    let seed = own_device_seed_epoch(
        &dh,
        &identity_public,
        &sender_device_id,
        &receiver_device_id,
        &label,
    );

    VectorContext {
        identity_public,
        sender_device_id,
        receiver_device_id,
        s_exchange,
        r_exchange,
        s_signing,
        r_signing,
        r_refresh,
        s_ephemeral,
        label,
        dh,
        seed,
        week: inp["week"].as_u64().expect("week") as u32,
        attempt: inp["attempt"].as_u64().expect("attempt") as u8,
        refresh_number: inp["refresh_number"].as_u64().expect("refresh_number") as u32,
        send_again: inp["send_again"].as_bool().expect("send_again"),
    }
}

// @internal
#[test]
fn own_device_seed_epoch_and_reverse_direction_match_python_vectors() {
    let v = load_vectors();
    let mut ctx = build_context(&v);
    let derived = &v["derived"];

    assert_eq!(&ctx.dh, &hex_array::<32>(&derived["dh_secret"]));
    assert_eq!(ctx.label.as_bytes(), &hex_array::<64>(&derived["label"]));
    assert_eq!(
        ctx.s_signing.public_key().as_bytes(),
        &hex_array::<32>(&derived["s_signing_public"])
    );
    assert_eq!(
        ctx.r_signing.public_key().as_bytes(),
        &hex_array::<32>(&derived["r_signing_public"])
    );
    assert_eq!(ctx.seed.number(), 0);
    verify_epoch(&mut ctx.seed, &v["seed_epoch"]);

    let rev_label = Label::new(ctx.r_exchange.public_key(), ctx.s_exchange.public_key());
    let rev_seed = own_device_seed_epoch(
        &ctx.dh,
        &ctx.identity_public,
        &ctx.receiver_device_id,
        &ctx.sender_device_id,
        &rev_label,
    );
    assert_eq!(rev_seed.id(), hex_array::<16>(&v["reverse_seed_epoch_id"]));
    assert_ne!(rev_seed.id(), ctx.seed.id());
}

// @internal
#[test]
fn own_device_signed_refresh_and_companion_notice_match_python_vectors() {
    let v = load_vectors();
    let ctx = build_context(&v);
    let rv = &v["refresh"];

    let ptag = proof_tag(
        ctx.seed.proof_key(),
        ctx.refresh_number,
        ctx.r_refresh.public_key(),
        &ctx.seed.id(),
        ctx.send_again,
    );
    assert_eq!(ptag, hex_array::<16>(&rv["proof_tag"]));

    let addr = refresh_address(ctx.seed.control_key(), ctx.week, ctx.attempt);
    assert_eq!(addr.tag, hex_array::<16>(&rv["address"]["tag"]));
    assert_eq!(&*addr.key, &hex_array::<32>(&rv["address"]["mk"]));

    let pt = Record::Refresh {
        refresh_public: *ctx.r_refresh.public_key(),
        number: ctx.refresh_number,
        proof_tag: ptag,
        send_again: ctx.send_again,
    }
    .to_plaintext();
    assert_eq!(&*pt, &hex_array::<64>(&rv["plaintext"]));

    let sealed = seal(&addr, &pt);
    assert_eq!(sealed, hex_array::<NOTICE_BYTES>(&rv["notice"]));

    let record_hash: [u8; 32] = Sha256::digest(sealed).into();
    assert_eq!(record_hash, hex_array::<32>(&rv["record_hash"]));

    let transcript = OwnRefreshTranscript {
        identity_public: &ctx.identity_public,
        sender_device_id: &ctx.sender_device_id,
        receiver_device_id: &ctx.receiver_device_id,
        base_epoch_id: &ctx.seed.id(),
        week: ctx.week,
        attempt: ctx.attempt,
        number: ctx.refresh_number,
        refresh_public: ctx.r_refresh.public_key(),
        proof_tag: &ptag,
        send_again: ctx.send_again,
    };
    assert_eq!(transcript.payload(), hex_vec(&rv["sign_payload"]));

    let sig = transcript.sign(&ctx.r_signing);
    assert_eq!(sig, hex_array::<64>(&rv["signature"]));

    let sig_addr =
        own_refresh_signature_address(ctx.seed.control_key(), ctx.week, ctx.attempt, &record_hash);
    assert_eq!(
        sig_addr.tag,
        hex_array::<16>(&rv["signature_address"]["tag"])
    );
    assert_eq!(
        &*sig_addr.key,
        &hex_array::<32>(&rv["signature_address"]["mk"])
    );

    let sig_notice = seal(&sig_addr, &sig);
    assert_eq!(
        sig_notice,
        hex_array::<NOTICE_BYTES>(&rv["signature_notice"])
    );
    let opened_sig = open(&sig_addr, &sig_notice).expect("companion signature opens");
    assert_eq!(*opened_sig, sig);
}

// @internal
#[test]
fn own_device_signed_opening_and_companion_notice_match_python_vectors() {
    let v = load_vectors();
    let ctx = build_context(&v);
    let ov = &v["opening"];

    let mut by_sender = open_as_sender(
        &ctx.seed,
        &ctx.label,
        ctx.refresh_number,
        ctx.r_refresh.public_key(),
        &ctx.s_ephemeral,
        &ctx.s_exchange,
        ctx.r_exchange.public_key(),
    )
    .expect("sender opens");
    let mut by_receiver = open_as_receiver(
        &ctx.seed,
        &ctx.label,
        ctx.refresh_number,
        &ctx.r_refresh,
        ctx.s_ephemeral.public_key(),
        ctx.s_exchange.public_key(),
        &ctx.r_exchange,
    )
    .expect("receiver opens");

    assert_eq!(by_sender.confirmation, hex_array::<16>(&ov["conf"]));
    assert_eq!(by_receiver.confirmation, by_sender.confirmation);
    verify_epoch(&mut by_sender.epoch, &ov["epoch"]);
    verify_epoch(&mut by_receiver.epoch, &ov["epoch"]);

    let kid = key_id(ctx.r_refresh.public_key());
    assert_eq!(kid, hex_array::<8>(&ov["key_id"]));

    let addr = opening_address(ctx.seed.opening_key(), ctx.refresh_number, ctx.attempt);
    assert_eq!(addr.tag, hex_array::<16>(&ov["address"]["tag"]));
    assert_eq!(&*addr.key, &hex_array::<32>(&ov["address"]["mk"]));

    let pt = Record::Opening {
        ephemeral_public: *ctx.s_ephemeral.public_key(),
        number: ctx.refresh_number,
        key_id: kid,
        confirmation: by_sender.confirmation,
    }
    .to_plaintext();
    assert_eq!(&*pt, &hex_array::<64>(&ov["plaintext"]));

    let sealed = seal(&addr, &pt);
    assert_eq!(sealed, hex_array::<NOTICE_BYTES>(&ov["notice"]));

    let record_hash: [u8; 32] = Sha256::digest(sealed).into();
    assert_eq!(record_hash, hex_array::<32>(&ov["record_hash"]));

    let transcript = OwnOpeningTranscript {
        identity_public: &ctx.identity_public,
        sender_device_id: &ctx.sender_device_id,
        receiver_device_id: &ctx.receiver_device_id,
        base_epoch_id: &ctx.seed.id(),
        number: ctx.refresh_number,
        attempt: ctx.attempt,
        ephemeral_public: ctx.s_ephemeral.public_key(),
        refresh_public: ctx.r_refresh.public_key(),
        key_id: &kid,
        confirmation: &by_sender.confirmation,
    };
    assert_eq!(transcript.payload(), hex_vec(&ov["sign_payload"]));

    let sig = transcript.sign(&ctx.s_signing);
    assert_eq!(sig, hex_array::<64>(&ov["signature"]));

    let sig_addr = own_opening_signature_address(
        ctx.seed.opening_key(),
        ctx.refresh_number,
        ctx.attempt,
        &record_hash,
    );
    assert_eq!(
        sig_addr.tag,
        hex_array::<16>(&ov["signature_address"]["tag"])
    );
    assert_eq!(
        &*sig_addr.key,
        &hex_array::<32>(&ov["signature_address"]["mk"])
    );

    let sig_notice = seal(&sig_addr, &sig);
    assert_eq!(
        sig_notice,
        hex_array::<NOTICE_BYTES>(&ov["signature_notice"])
    );
    let opened_sig = open(&sig_addr, &sig_notice).expect("companion signature opens");
    assert_eq!(*opened_sig, sig);
}
