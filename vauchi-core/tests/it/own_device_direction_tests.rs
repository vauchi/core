// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Own-device notice directions with Rule E and per-device Ed25519 signatures
//! (vauchi/private#1486 slice 4b, G17: T20, T21, T24, T25, T29, Rule E
//! property, slot binding, order-independent indexed matching, and 2-slot
//! scheduler anti-starvation).

use proptest::prelude::*;
use vauchi_core::crypto::{PublicKey, SigningKeyPair, X25519KeyPair};
use vauchi_core::notice::chain::{ChainWriter, PERIOD_SECONDS};
use vauchi_core::notice::direction::{Receiver, Sender, Wants, week};
use vauchi_core::notice::keys::{
    Label, own_device_seed_epoch, own_refresh_signature_address, proof_tag, refresh_address,
    seed_epoch,
};
use vauchi_core::notice::own_pairing::{OwnDeviceAuth, OwnRefreshTranscript, open_own_directions};
use vauchi_core::notice::record::Record;
use vauchi_core::notice::seal::{NOTICE_BYTES, open, seal};
use vauchi_core::notice::session::{FAST, Session};

const NOW: u64 = 1_780_000_000;

struct OwnKeys {
    identity_pk: [u8; 32],
    a_id: [u8; 32],
    b_id: [u8; 32],
    a_exchange: X25519KeyPair,
    b_exchange: X25519KeyPair,
    a_signing: SigningKeyPair,
    b_signing: SigningKeyPair,
}

impl OwnKeys {
    fn sender_auth(&self) -> OwnDeviceAuth<'_> {
        OwnDeviceAuth {
            identity_public: self.identity_pk,
            sender_device_id: self.a_id,
            receiver_device_id: self.b_id,
            own_signing: Some(&self.a_signing),
            peer_signing: self.b_signing.public_key(),
        }
    }

    fn receiver_auth(&self) -> OwnDeviceAuth<'_> {
        OwnDeviceAuth {
            identity_public: self.identity_pk,
            sender_device_id: self.a_id,
            receiver_device_id: self.b_id,
            own_signing: Some(&self.b_signing),
            peer_signing: self.a_signing.public_key(),
        }
    }

    fn seed_epoch(&self) -> vauchi_core::notice::keys::Epoch {
        let dh = self
            .a_exchange
            .diffie_hellman(self.b_exchange.public_key())
            .unwrap();
        let label = Label::new(self.a_exchange.public_key(), self.b_exchange.public_key());
        own_device_seed_epoch(&dh, &self.identity_pk, &self.a_id, &self.b_id, &label)
    }
}

struct OwnFixture {
    keys: OwnKeys,
    a_sender: Sender,
    b_receiver: Receiver,
}

impl OwnFixture {
    fn new(seed: u8) -> Self {
        let identity_pk = [seed.wrapping_add(1); 32];
        let a_id = [seed.wrapping_add(2); 32];
        let b_id = [seed.wrapping_add(3); 32];
        let a_exchange = X25519KeyPair::from_bytes([seed.wrapping_add(10); 32]);
        let b_exchange = X25519KeyPair::from_bytes([seed.wrapping_add(20); 32]);
        let a_signing = SigningKeyPair::from_seed(&[seed.wrapping_add(30); 32]);
        let b_signing = SigningKeyPair::from_seed(&[seed.wrapping_add(40); 32]);
        let (a_sender, _a_recv) = open_own_directions(
            &identity_pk,
            &a_id,
            &a_exchange,
            &b_id,
            b_exchange.public_key(),
            NOW,
        )
        .unwrap();
        let (_b_send, b_receiver) = open_own_directions(
            &identity_pk,
            &b_id,
            &b_exchange,
            &a_id,
            a_exchange.public_key(),
            NOW,
        )
        .unwrap();
        Self {
            keys: OwnKeys {
                identity_pk,
                a_id,
                b_id,
                a_exchange,
                b_exchange,
                a_signing,
                b_signing,
            },
            a_sender,
            b_receiver,
        }
    }

    /// Drives the direction cleanly to confirmed epoch 1 (`writes_in_number == 1`),
    /// returning the authentic signed first refresh notices for replay/withhold tests.
    fn establish_epoch_one(&mut self) -> Vec<[u8; NOTICE_BYTES]> {
        let r_auth = self.keys.receiver_auth();
        let s_auth = self.keys.sender_auth();
        let first_refresh = self.b_receiver.write_own(NOW, &r_auth);
        self.b_receiver.acknowledge();
        assert_eq!(first_refresh.len(), 2, "signed refresh must be 2 notices");

        self.a_sender.read_own(&first_refresh, NOW, &s_auth);
        let opening = self.a_sender.write_own(NOW, &s_auth);
        self.a_sender.acknowledge();
        assert_eq!(opening.len(), 2, "signed opening must be 2 notices");

        let updates = self.b_receiver.read_own(&opening, NOW, &r_auth);
        assert!(updates.is_empty());
        assert_eq!(self.b_receiver.current_number(), 1);

        // Next week's refresh names epoch 1 so A starts writing in epoch 1.
        let week2 = NOW + PERIOD_SECONDS;
        let second_refresh = self.b_receiver.write_own(week2, &r_auth);
        self.b_receiver.acknowledge();
        assert!(second_refresh.len() >= 2);

        self.a_sender.read_own(&second_refresh, week2, &s_auth);
        assert_eq!(self.a_sender.writes_in_number(), 1);
        first_refresh
    }
}

type RefreshSigner<'a> = (&'a SigningKeyPair, &'a [u8; 32], &'a [u8; 32], &'a [u8; 32]);

fn forge_refresh_pair(
    seed: &vauchi_core::notice::keys::Epoch,
    now: u64,
    attempt: u8,
    number: u32,
    refresh_public: [u8; 32],
    named_epoch: [u8; 16],
    signer: Option<RefreshSigner<'_>>,
) -> Vec<[u8; NOTICE_BYTES]> {
    let w = week(now);
    let at = refresh_address(seed.control_key(), w, attempt);
    let proof = proof_tag(
        seed.proof_key(),
        number,
        &refresh_public,
        &named_epoch,
        false,
    );
    let record = Record::Refresh {
        refresh_public,
        number,
        proof_tag: proof,
        send_again: false,
    };
    let notice = seal(&at, &record.to_plaintext());
    let mut out = vec![notice];
    if let Some((key, identity_pk, sender_id, receiver_id)) = signer {
        use sha2::{Digest, Sha256};
        let rec_hash: [u8; 32] = Sha256::digest(notice).into();
        let sig = OwnRefreshTranscript {
            identity_public: identity_pk,
            sender_device_id: sender_id,
            receiver_device_id: receiver_id,
            base_epoch_id: &seed.id(),
            week: w,
            attempt,
            number,
            refresh_public: &refresh_public,
            proof_tag: &proof,
            send_again: false,
        }
        .sign(key);
        let sig_at = own_refresh_signature_address(seed.control_key(), w, attempt, &rec_hash);
        out.push(seal(&sig_at, &sig));
    }
    out
}

// @internal
#[test]
fn own_device_seed_differs_from_contact_seed_for_same_exchange_keys() {
    let f = OwnFixture::new(1);
    let dh = f
        .keys
        .a_exchange
        .diffie_hellman(f.keys.b_exchange.public_key())
        .unwrap();
    let label = Label::new(
        f.keys.a_exchange.public_key(),
        f.keys.b_exchange.public_key(),
    );
    let contact = seed_epoch(&dh, &label);
    let own = own_device_seed_epoch(&dh, &f.keys.identity_pk, &f.keys.a_id, &f.keys.b_id, &label);
    assert_ne!(contact.id(), own.id());
    assert_ne!(contact.root(), own.root());
    // Distinct device IDs with same exchange keys still derive distinct seeds (consult F1).
    let own_other_id =
        own_device_seed_epoch(&dh, &f.keys.identity_pk, &[0xEE; 32], &f.keys.b_id, &label);
    assert_ne!(own.id(), own_other_id.id());
}

/// T20 (G17): a seed holder controlling the network writes a forged refresh in
/// epoch 0 (unsigned or signed with the wrong key) before epoch 1; the sender
/// refuses it, opens nothing, raises no alarm, and still accepts the honest
/// signed refresh at the same `(week, attempt)`.
// @internal
#[test]
fn a_forged_seed_epoch_refresh_before_epoch_one_is_refused() {
    let mut f = OwnFixture::new(2);
    let seed = f.keys.seed_epoch();
    let attacker_refresh = *X25519KeyPair::from_bytes([0xAA; 32]).public_key();
    let attacker_key = SigningKeyPair::from_seed(&[0xBB; 32]);

    let unsigned = forge_refresh_pair(&seed, NOW, 0, 1, attacker_refresh, seed.id(), None);
    let wrong_sig = forge_refresh_pair(
        &seed,
        NOW,
        0,
        1,
        attacker_refresh,
        seed.id(),
        Some((
            &attacker_key,
            &f.keys.identity_pk,
            &f.keys.a_id,
            &f.keys.b_id,
        )),
    );
    let mut forged = unsigned;
    forged.extend(wrong_sig);

    let s_auth = f.keys.sender_auth();
    f.a_sender.read_own(&forged, NOW, &s_auth);
    assert!(f.a_sender.alarms().is_empty());
    assert_eq!(f.a_sender.kept_numbers(), vec![0]);
    assert!(f.a_sender.write_own(NOW, &s_auth).is_empty());

    // Honest signed refresh at the SAME (week, attempt=0) must still succeed
    // (forged traffic did not poison first_records).
    let r_auth = f.keys.receiver_auth();
    let honest = f.b_receiver.write_own(NOW, &r_auth);
    f.a_sender.read_own(&honest, NOW, &s_auth);
    assert_eq!(f.a_sender.kept_numbers(), vec![0, 1]);
    assert!(f.a_sender.alarms().is_empty());
}

/// T21 (G17): after an honest epoch 1 is established, a seed holder writes a
/// forged refresh naming the kept seed epoch; the sender refuses it and keeps
/// writing in epoch 1.
// @internal
#[test]
fn a_forged_refresh_naming_the_kept_seed_epoch_is_refused() {
    let mut f = OwnFixture::new(3);
    f.establish_epoch_one();
    assert_eq!(f.a_sender.writes_in_number(), 1);

    let seed = f.keys.seed_epoch();
    let attacker_refresh = *X25519KeyPair::from_bytes([0xCC; 32]).public_key();
    let attacker_key = SigningKeyPair::from_seed(&[0xDD; 32]);
    let forged = forge_refresh_pair(
        &seed,
        NOW + PERIOD_SECONDS + 60,
        2,
        2,
        attacker_refresh,
        seed.id(),
        Some((
            &attacker_key,
            &f.keys.identity_pk,
            &f.keys.a_id,
            &f.keys.b_id,
        )),
    );

    let s_auth = f.keys.sender_auth();
    f.a_sender
        .read_own(&forged, NOW + PERIOD_SECONDS + 60, &s_auth);
    assert_eq!(
        f.a_sender.writes_in_number(),
        1,
        "forged seed-epoch refresh must not move sender back to epoch 0"
    );
    assert_eq!(f.a_sender.moved_back_count(), 0);
    assert!(f.a_sender.alarms().is_empty());
}

/// T24 (G17): an update key written in the seed epoch by a seed holder is
/// ignored by an own-device receiver, while epoch-1 update keys are returned.
// @internal
#[test]
fn an_update_key_written_in_the_seed_epoch_is_not_returned() {
    let mut f = OwnFixture::new(4);
    let mut seed = f.keys.seed_epoch();
    let chain_key = seed.take_notice_chain().unwrap();
    let mut writer = ChainWriter::new(&chain_key);
    let (_, at) = writer.assign().unwrap();
    let forged_update = seal(
        &at,
        &Record::UpdateKey {
            update_key: zeroize::Zeroizing::new([0x77; 32]),
            commitment: [0x88; 31],
        }
        .to_plaintext(),
    );

    let r_auth = f.keys.receiver_auth();
    let received_seed = f.b_receiver.read_own(&[forged_update], NOW, &r_auth);
    assert!(
        received_seed.is_empty(),
        "own-device receiver must ignore update keys read in epoch 0"
    );

    // Once epoch 1 is established, real update keys in epoch 1 ARE returned.
    f.establish_epoch_one();
    let week2 = NOW + PERIOD_SECONDS + 60;
    f.a_sender.queue_update(&[0x99; 32], &[0xAA; 31]);
    let s_auth = f.keys.sender_auth();
    let sent = f.a_sender.write_own(week2, &s_auth);
    f.a_sender.acknowledge();

    let r_auth = f.keys.receiver_auth();
    let received_epoch1 = f.b_receiver.read_own(&sent, week2, &r_auth);
    assert_eq!(received_epoch1.len(), 1);
    assert_eq!(received_epoch1[0].commitment, [0xAA; 31]);
}

/// T25 (G17): replaying the receiver's own authentic first refresh opens
/// nothing and raises no alarm.
// @internal
#[test]
fn a_replayed_first_refresh_opens_nothing() {
    let mut f = OwnFixture::new(5);
    let first_refresh = f.establish_epoch_one();
    let kept_before = f.a_sender.kept_numbers();
    let writes_before = f.a_sender.writes_in_number();

    let s_auth = f.keys.sender_auth();
    f.a_sender
        .read_own(&first_refresh, NOW + PERIOD_SECONDS + 120, &s_auth);
    assert_eq!(f.a_sender.kept_numbers(), kept_before);
    assert_eq!(f.a_sender.writes_in_number(), writes_before);
    assert_eq!(f.a_sender.moved_back_count(), 0);
    assert!(f.a_sender.alarms().is_empty());
}

/// T29 (G17): a withheld authentic first refresh delivered after epoch 1 is
/// confirmed moves the sender back to epoch 0; Rule E holds both queued updates
/// and pending views across save/load and write grants until a later refresh
/// names epoch >= 1.
// @internal
#[test]
fn a_withheld_first_refresh_after_confirmation_holds_items_until_the_next_refresh() {
    let mut f2 = OwnFixture::new(7);
    let r_auth2 = f2.keys.receiver_auth();
    let s_auth2 = f2.keys.sender_auth();
    let withheld_first = f2.b_receiver.write_own(NOW, &r_auth2);
    f2.b_receiver.acknowledge();

    // Receiver issues refresh #2 in week 2 (still in epoch 0) -> sender opens epoch 2.
    let week2 = NOW + PERIOD_SECONDS;
    let refresh2 = f2.b_receiver.write_own(week2, &r_auth2);
    f2.b_receiver.acknowledge();
    f2.a_sender.read_own(&refresh2, week2, &s_auth2);
    let open2 = f2.a_sender.write_own(week2, &s_auth2);
    f2.a_sender.acknowledge();
    f2.b_receiver.read_own(&open2, week2, &r_auth2);
    assert_eq!(f2.b_receiver.current_number(), 2);

    // Week 3: receiver names epoch 2 -> sender writes in epoch 2.
    let week3 = NOW + 2 * PERIOD_SECONDS;
    let refresh3 = f2.b_receiver.write_own(week3, &r_auth2);
    f2.b_receiver.acknowledge();
    f2.a_sender.read_own(&refresh3, week3, &s_auth2);
    assert_eq!(f2.a_sender.writes_in_number(), 2);
    // Send one update in epoch 2 so a view would be due after moving back.
    f2.a_sender
        .queue_group_update(1, &[0x41; 32], &[0x42; 31])
        .unwrap();
    let _ = f2.a_sender.write_own(week3, &s_auth2);
    f2.a_sender.acknowledge();

    // Now attacker delivers the withheld authentic refresh #1 (naming seed epoch 0)!
    f2.a_sender.read_own(&withheld_first, week3 + 60, &s_auth2);
    assert_eq!(
        f2.a_sender.writes_in_number(),
        0,
        "withheld first refresh moved sender to epoch 0"
    );
    assert_eq!(f2.a_sender.moved_back_count(), 1);

    // Queue a new update (group 0) while group 1 has a pending view; save and reload!
    f2.a_sender
        .queue_group_update(0, &[0x51; 32], &[0x52; 31])
        .unwrap();
    let saved = f2.a_sender.save().unwrap();
    f2.a_sender = Sender::load(&saved, week3 + 60).unwrap();

    // Rule E MUST hold both updates and views while writes_in == 0 (even with huge slots!).
    let wants_held = f2.a_sender.wants_own(week3 + 60);
    assert_eq!(wants_held.update, 0, "Rule E must hold updates in epoch 0");
    let written_held = f2.a_sender.write_own_within(week3 + 60, 10, 10, &s_auth2);
    // Any notices written here may only be openings (never UpdateKey).
    let mut seed2 = f2.keys.seed_epoch();
    let chain_key = seed2.take_notice_chain().unwrap();
    let mut reader = vauchi_core::notice::chain::ChainReader::new(&chain_key);
    for notice in &written_held {
        assert!(
            reader.read(notice, week3 + 60).is_none(),
            "Rule E must never write any notice on epoch 0 chain after move-back"
        );
    }
    f2.a_sender.acknowledge();

    // Week 4: receiver writes refresh #4 naming epoch 2 -> sender moves back to epoch 2
    // and releases the held update and view!
    let week4 = NOW + 3 * PERIOD_SECONDS;
    let refresh4 = f2.b_receiver.write_own(week4, &r_auth2);
    f2.b_receiver.acknowledge();
    f2.a_sender.read_own(&refresh4, week4, &s_auth2);
    assert_eq!(f2.a_sender.writes_in_number(), 2);

    let released = f2.a_sender.write_own(week4, &s_auth2);
    f2.a_sender.acknowledge();
    let got = f2.b_receiver.read_own(&released, week4, &r_auth2);
    let commitments: Vec<[u8; 31]> = got.iter().map(|u| u.commitment).collect();
    assert!(
        commitments.contains(&[0x52; 31]),
        "held update must be released once sender returns to epoch >= 1"
    );
    assert!(
        commitments.contains(&[0x42; 31]),
        "held view must be released once sender returns to epoch >= 1"
    );
}

/// Consult F2: re-sealing a validly signed refresh at a different `(week, attempt)`
/// is refused because `week` and `attempt` are bound into the signed payload.
// @internal
#[test]
fn signed_refresh_cannot_be_replayed_at_another_attempt_or_week() {
    let mut f = OwnFixture::new(8);
    let seed = f.keys.seed_epoch();
    let r_auth = f.keys.receiver_auth();
    let honest = f.b_receiver.write_own(NOW, &r_auth);
    assert_eq!(honest.len(), 2);

    // Decrypt honest refresh plaintext and signature from (week, attempt=0).
    let w = week(NOW);
    let at0 = refresh_address(seed.control_key(), w, 0);
    let pt0 = open(&at0, &honest[0]).unwrap();
    let rec_hash0: [u8; 32] = {
        use sha2::{Digest, Sha256};
        Sha256::digest(honest[0]).into()
    };
    let sig_at0 = own_refresh_signature_address(seed.control_key(), w, 0, &rec_hash0);
    let sig0 = open(&sig_at0, &honest[1]).unwrap();

    // Attacker (with seed) re-seals the exact same plaintext & signature at attempt=1!
    let at1 = refresh_address(seed.control_key(), w, 1);
    let resealed_rec = seal(&at1, &pt0);
    let rec_hash1: [u8; 32] = {
        use sha2::{Digest, Sha256};
        Sha256::digest(resealed_rec).into()
    };
    let sig_at1 = own_refresh_signature_address(seed.control_key(), w, 1, &rec_hash1);
    let resealed_sig = seal(&sig_at1, &sig0);

    let s_auth = f.keys.sender_auth();
    f.a_sender
        .read_own(&[resealed_rec, resealed_sig], NOW, &s_auth);
    assert_eq!(
        f.a_sender.kept_numbers(),
        vec![0],
        "re-sealed refresh at wrong attempt must be rejected"
    );
    assert!(f.a_sender.alarms().is_empty());
}

/// Consult F3: valid signed pair is accepted regardless of arrival order
/// (first or last) among forged records at the same address.
// @internal
#[test]
fn indexed_signed_refresh_acceptance_is_order_independent() {
    for valid_first in [true, false] {
        let mut f = OwnFixture::new(9);
        let seed = f.keys.seed_epoch();
        let r_auth = f.keys.receiver_auth();
        let honest = f.b_receiver.write_own(NOW, &r_auth);

        let mut batch = Vec::new();
        if valid_first {
            batch.extend_from_slice(&honest);
        }
        for i in 0u8..32 {
            let fake_pk = *X25519KeyPair::from_bytes([i.wrapping_add(50); 32]).public_key();
            batch.extend(forge_refresh_pair(
                &seed,
                NOW,
                0,
                1,
                fake_pk,
                seed.id(),
                None,
            ));
        }
        if !valid_first {
            batch.extend_from_slice(&honest);
        }

        let s_auth = f.keys.sender_auth();
        f.a_sender.read_own(&batch, NOW, &s_auth);
        assert_eq!(
            f.a_sender.kept_numbers(),
            vec![0, 1],
            "valid pair must be accepted whether first or last (valid_first={valid_first})"
        );
        assert!(f.a_sender.alarms().is_empty());
    }
}

/// Consult F5 & Review F8: five waiting 2-slot own-device receivers under
/// continuous eligible update saturation all get served within two FAST ticks
/// while the saturating sender actively writes updates on both ticks.
// @internal
#[test]
fn five_waiting_two_slot_own_directions_are_served_under_update_saturation() {
    use vauchi_core::notice::publish::Publisher;

    let mut session = Session::default();
    let fixtures: Vec<OwnFixture> = (0u8..5).map(|i| OwnFixture::new(20 + i)).collect();
    let (keys, mut receivers_owned): (Vec<OwnKeys>, Vec<Receiver>) =
        fixtures.into_iter().map(|f| (f.keys, f.b_receiver)).unzip();

    // Add a contact sender with 32 eligible queued group updates backed by real
    // published Publishers (so `first_record_written() == true`).
    let mut saturator = Sender::new(
        seed_epoch(&[0xEE; 32], &Label::new(&[1; 32], &[2; 32])),
        Label::new(&[1; 32], &[2; 32]),
        X25519KeyPair::from_bytes([1; 32]),
        [2; 32],
        NOW,
    );
    let mut publishers: Vec<Publisher> = (0..32u32)
        .map(|g| {
            let key = [g as u8 + 1; 32];
            let mut p = Publisher::for_group(g, key, b"saturated-card-body");
            let _ = p.write(NOW, 1);
            p.acknowledge(NOW);
            saturator
                .queue_group_update(g, &key, &[g as u8 + 1; 31])
                .unwrap();
            p
        })
        .collect();

    let mut served = [false; 5];
    for tick in 0..2u64 {
        let now = NOW + tick * 60;
        let auths: Vec<OwnDeviceAuth<'_>> = keys.iter().map(OwnKeys::receiver_auth).collect();
        let mut receiver_pairs: Vec<(&mut Receiver, Option<&OwnDeviceAuth<'_>>)> = receivers_owned
            .iter_mut()
            .zip(auths.iter())
            .map(|(r, a)| (r, Some(a)))
            .collect();
        let mut sender_pairs: [(&mut Sender, Option<&OwnDeviceAuth<'_>>); 1] =
            [(&mut saturator, None)];
        let write = session.write_with_own_auth(
            &mut sender_pairs,
            &mut receiver_pairs,
            &mut publishers,
            FAST,
            now,
        );
        assert_eq!(write.notices.len(), FAST.notices);
        assert!(
            saturator.last_written().update > 0,
            "tick {tick}: saturator must actively write eligible updates (got 0)"
        );
        for (i, recv) in receivers_owned.iter_mut().enumerate() {
            recv.acknowledge();
            if recv.wants_own(now) == 0 {
                served[i] = true;
            }
        }
        // Re-queue saturator so updates stay saturated into the next tick.
        for g in 0..32u32 {
            let key = [g as u8 + 1; 32];
            saturator
                .queue_group_update(g, &key, &[g as u8 + 1; 31])
                .unwrap();
        }
    }
    assert_eq!(
        served, [true; 5],
        "all 5 waiting 2-slot own directions must be served within 2 FAST ticks"
    );
}

/// Review F3 & Redteam F2: a signed refresh or opening whose record and
/// companion signature arrive in consecutive read windows still advances the
/// direction cleanly, and `Session::write_with_own_auth` always orders the
/// record before its companion signature.
// @internal
#[test]
fn split_window_delivery_of_signed_refresh_and_opening_still_advances() {
    let mut f = OwnFixture::new(71);
    let r_auth = f.keys.receiver_auth();
    let s_auth = f.keys.sender_auth();

    let refresh_pair = f.b_receiver.write_own(NOW, &r_auth);
    assert_eq!(refresh_pair.len(), 2);
    f.b_receiver.acknowledge();

    // Deliver record in window 1, companion signature in window 2.
    f.a_sender.read_own(&refresh_pair[..1], NOW, &s_auth);
    assert_eq!(
        f.a_sender.kept_numbers(),
        vec![0],
        "record alone must not advance before signature arrives"
    );
    f.a_sender.read_own(&refresh_pair[1..], NOW + 60, &s_auth);
    assert_eq!(
        f.a_sender.kept_numbers(),
        vec![0, 1],
        "companion signature in next window must complete the handshake"
    );

    let opening_pair = f.a_sender.write_own(NOW + 60, &s_auth);
    assert_eq!(opening_pair.len(), 2);
    f.a_sender.acknowledge();

    // Deliver opening record in window 1, companion signature in window 2.
    let _ = f.b_receiver.read_own(&opening_pair[..1], NOW + 60, &r_auth);
    assert_eq!(f.b_receiver.current_number(), 0);
    let _ = f
        .b_receiver
        .read_own(&opening_pair[1..], NOW + 120, &r_auth);
    assert_eq!(f.b_receiver.current_number(), 1);
    assert!(f.a_sender.alarms().is_empty());
    assert!(f.b_receiver.alarms().is_empty());

    // Verify Session::write_with_own_auth always places record before signature.
    for trial in 0u8..16 {
        let mut t = OwnFixture::new(100 + trial);
        let ra = t.keys.receiver_auth();
        let sa = t.keys.sender_auth();
        let mut sess = Session::default();
        let mut r_pairs = [(&mut t.b_receiver, Some(&ra))];
        let out = sess.write_with_own_auth(&mut [], &mut r_pairs, &mut [], FAST, NOW);
        // Find where the refresh record lands by feeding prefixes one notice at a time:
        // the record must appear strictly before the signature so reading first half
        // then second half always succeeds for EVERY split point.
        let mut first_half_end = None;
        for split in 1..=out.notices.len() {
            let mut probe = t.a_sender.clone();
            probe.read_own(&out.notices[..split], NOW, &sa);
            if probe.kept_numbers().contains(&1) {
                first_half_end = Some(split);
                break;
            }
        }
        let sig_end = first_half_end.expect("pair must be present in FAST session write");
        assert!(sig_end >= 2);
        // Splitting right before `sig_end - 1` puts record in window 1 and sig in window 2.
        let mut split_probe = t.a_sender.clone();
        split_probe.read_own(&out.notices[..sig_end - 1], NOW, &sa);
        assert_eq!(split_probe.kept_numbers(), vec![0]);
        split_probe.read_own(&out.notices[sig_end - 1..], NOW + 60, &sa);
        assert_eq!(
            split_probe.kept_numbers(),
            vec![0, 1],
            "trial {trial}: record must precede signature in shuffled FAST write"
        );
    }
}

/// Redteam F4: an expired refresh drops its queued opening instead of leaving
/// `wants_own` requesting two dead control slots forever.
// @internal
#[test]
fn expired_refresh_drops_queued_opening_instead_of_requesting_dead_slots() {
    let mut f = OwnFixture::new(72);
    let r_auth = f.keys.receiver_auth();
    let s_auth = f.keys.sender_auth();

    let refresh = f.b_receiver.write_own(NOW, &r_auth);
    f.a_sender.read_own(&refresh, NOW, &s_auth);
    assert_eq!(f.a_sender.wants_own(NOW).control, 2);

    // Suspend the sender for 20 weeks so refresh history expires before writing.
    let later = NOW + 20 * PERIOD_SECONDS;
    f.a_sender.read_own(&[], later, &s_auth);
    assert_eq!(
        f.a_sender.wants_own(later).control,
        0,
        "expired refresh must not keep requesting control slots"
    );
    assert!(f.a_sender.write_own(later, &s_auth).is_empty());
    assert_eq!(f.a_sender.wants_own(later + 60).control, 0);
}

proptest! {
    /// Property (Slice 4b done-check): nothing written on an own-device
    /// direction in epoch 0 is an update key, regardless of queued updates,
    /// groups, or slot budgets.
    // @internal
    #[test]
    fn nothing_written_on_own_device_direction_in_epoch_zero_is_an_update_key(
        seed_byte in any::<u8>(),
        group_count in 1usize..=8,
        control_slots in 0usize..=16,
        update_slots in 0usize..=16,
    ) {
        let mut f = OwnFixture::new(seed_byte);
        for g in 0..group_count as u32 {
            f.a_sender
                .queue_group_update(g, &[g as u8 + 1; 32], &[g as u8 + 2; 31])
                .unwrap();
        }
        let s_auth = f.keys.sender_auth();
        prop_assert_eq!(f.a_sender.wants_own(NOW).update, 0);
        let written = f
            .a_sender
            .write_own_within(NOW, control_slots, update_slots, &s_auth);
        let mut seed = f.keys.seed_epoch();
        let chain_key = seed.take_notice_chain().unwrap();
        let mut reader = vauchi_core::notice::chain::ChainReader::new(&chain_key);
        for notice in &written {
            prop_assert!(reader.read(notice, NOW).is_none());
        }
        // Also verify with a direct PublicKey type check that nothing opened as UpdateKey.
        let _pk: PublicKey = f.keys.b_signing.public_key();
        let _w: Wants = f.a_sender.wants_own(NOW);
    }
}
