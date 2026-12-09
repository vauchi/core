// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The link burst's picture item never carries a stamp above the ceiling
//! (vauchi/private#1486, stamps red team `r26120917360533653` Codex F4, Kimi
//! F6).

use super::*;
use crate::avatar::generate_initials_avatar;

use crate::crypto::SymmetricKey;
use crate::sync::STAMP_CEILING;

const HOST: [u8; 32] = [3; 32];
const JOINER: [u8; 32] = [4; 32];
const NOW: u64 = 1_800_000_000;

/// The host holds its own picture with no stamp stored for it and builds
/// the burst item for a joiner owed that same picture under `owed`.
/// Returns the item and the stamp stored after it.
fn burst_of_an_unchanged_picture(owed: FieldStamp) -> (BurstPictureItem, Option<FieldStamp>) {
    let storage = Storage::in_memory(SymmetricKey::generate()).expect("storage");
    let mut card = ContactCard::new("Host");
    card.set_avatar(generate_initials_avatar([90, 10, 200], 32))
        .expect("a picture");
    storage.contacts().save_own_card(&card).expect("own card");
    let held: [u8; 32] = Sha256::digest(card.avatar().expect("picture")).into();
    let owed = OwedPictureRef {
        target: PictureTarget::OwnCard,
        hash: held,
        len: 100,
        stamp: owed,
    };
    let item = build_live_picture_item(&storage, HOST, &owed, NOW)
        .expect("built")
        .expect("an item");
    let stored = storage
        .sync()
        .load_field_timestamps()
        .expect("stamps")
        .get(&PictureTarget::OwnCard.conflict_key())
        .copied();
    (item, stored)
}

// @internal
#[test]
fn a_burst_picture_with_no_stored_stamp_stays_within_the_ceiling() {
    let (item, stored) = burst_of_an_unchanged_picture(FieldStamp {
        timestamp: STAMP_CEILING + 1,
        device_id: JOINER,
    });
    assert_eq!(
        (
            item.stamp.timestamp <= STAMP_CEILING,
            Some(item.stamp) == stored
        ),
        (true, true),
        "(the item's stamp within the ceiling, the item's stamp stored); item {:?}, stored \
         {stored:?}",
        item.stamp
    );
}

/// Gate-4 red team `r26120919363559685` Codex F1 corrects gate-3 Codex F4:
/// with nothing stored, the burst item of an unchanged picture owed under
/// the host's own stamp at the current second goes out under that stamp,
/// stored first, so the host's next picture edit at a frozen clock, stamped
/// as `build_own_picture_sync_item` stamps it, is newer.
// @internal
#[test]
fn a_burst_picture_with_no_stored_stamp_is_sent_under_the_owed_one_and_stored() {
    let owed = FieldStamp {
        timestamp: NOW,
        device_id: HOST,
    };
    let (item, stored) = burst_of_an_unchanged_picture(owed);
    let next_edit = next_monotonic_stamp(stored, HOST, NOW);
    assert_eq!(
        (
            item.stamp == owed,
            Some(item.stamp) == stored,
            next_edit > item.stamp
        ),
        (true, true, true),
        "(sent under the owed stamp, the sent stamp stored, the next edit newer); sent {:?}, \
         stored {stored:?}, next edit {next_edit:?}",
        item.stamp
    );
}

// The rule of the reply and the burst for the exact bytes asked for
// (vauchi/private#1486, gate-4 red team `r26120919363559685`): the stamp
// sent is the higher of the stamp stored for them and the usable stamp they
// were asked under, stored first; a new stamp is minted only when neither
// exists. Driven on engines at a frozen clock.

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use proptest::prelude::*;

use crate::clock::{Clock, FakeClock};
use crate::identity::DeviceInfo;
use crate::identity::DeviceNumber;

const ASKER: [u8; 32] = [9; 32];

fn frozen_at(seconds: u64) -> Arc<FakeClock> {
    Arc::new(FakeClock::new(UNIX_EPOCH + Duration::from_secs(seconds)))
}

fn engine_at(clock: &Arc<FakeClock>, name: &str) -> ProfileEngine {
    let shared: Arc<dyn Clock> = clock.clone();
    let mut engine = ProfileEngine::in_memory_with_clock(shared).expect("engine");
    engine.create_identity(name).expect("identity");
    engine
}

fn own_id(engine: &ProfileEngine) -> [u8; 32] {
    *engine.identity.as_ref().expect("identity").device_id()
}

/// The bytes of `engine`'s own picture as stored.
fn own_bytes(engine: &ProfileEngine) -> Vec<u8> {
    engine
        .storage
        .contacts()
        .load_own_card()
        .expect("card")
        .expect("own card")
        .avatar()
        .expect("a picture")
        .to_vec()
}

fn stored_own_stamp(engine: &ProfileEngine) -> Option<FieldStamp> {
    engine
        .storage
        .sync()
        .load_field_timestamps()
        .expect("stamps")
        .get(&PictureTarget::OwnCard.conflict_key())
        .copied()
}

fn store_own_stamp(engine: &ProfileEngine, stamp: Option<FieldStamp>) {
    let key = PictureTarget::OwnCard.conflict_key();
    let mut stamps = engine
        .storage
        .sync()
        .load_field_timestamps()
        .expect("stamps");
    match stamp {
        Some(stamp) => stamps.insert(key, stamp),
        None => stamps.remove(&key),
    };
    engine
        .storage
        .sync()
        .save_field_timestamps(&stamps)
        .expect("stamps saved");
}

/// A sender holding its own picture under `stored`, or under no stamp.
fn sender_holding(clock: &Arc<FakeClock>, stored: Option<u64>) -> ProfileEngine {
    let sender = engine_at(clock, "Sender");
    sender
        .set_own_avatar(&generate_initials_avatar([90, 10, 200], 32))
        .expect("a picture");
    let id = own_id(&sender);
    store_own_stamp(
        &sender,
        stored.map(|timestamp| FieldStamp {
            timestamp,
            device_id: id,
        }),
    );
    sender
}

/// What `sender` asked for its own picture under `asked` replies to a
/// sibling: the stamp of the reply.
fn reply_of(sender: &ProfileEngine, asked: FieldStamp) -> Option<FieldStamp> {
    let identity = sender.identity.as_ref().expect("identity");
    let asker = DeviceInfo::derive(
        identity.master_seed(),
        DeviceNumber::from_u32(1),
        "Asker".to_string(),
        NOW,
    )
    .to_registered(identity.master_seed());
    let asker_id = asker.device_id;
    let mut registry = identity.initial_device_registry();
    registry
        .add_device(asker, identity.signing_keypair())
        .expect("the asker is linked");
    sender
        .storage
        .device()
        .save_device_registry(&registry)
        .expect("registry saved");
    let bytes = own_bytes(sender);
    sender
        .answer_picture_request(
            &asker_id,
            &[OwedPictureRef {
                target: PictureTarget::OwnCard,
                hash: Sha256::digest(&bytes).into(),
                len: u32::try_from(bytes.len()).expect("a length"),
                stamp: asked,
            }],
        )
        .expect("answered");
    DeviceSyncOrchestrator::load(&sender.storage, identity.create_device_info(NOW), registry)
        .expect("orchestrator")
        .pending_for_device(&asker_id)
        .iter()
        .find_map(|item| match item {
            SyncItem::PictureDelivered { stamp, .. } => Some(*stamp),
            _ => None,
        })
}

/// The stamp of the burst item `sender` builds for a joiner owed its own
/// picture under `asked`.
fn burst_of(sender: &ProfileEngine, asked: FieldStamp) -> Option<FieldStamp> {
    let bytes = own_bytes(sender);
    let owed = OwedPictureRef {
        target: PictureTarget::OwnCard,
        hash: Sha256::digest(&bytes).into(),
        len: u32::try_from(bytes.len()).expect("a length"),
        stamp: asked,
    };
    build_live_picture_item(&sender.storage, own_id(sender), &owed, NOW)
        .expect("built")
        .map(|item| item.stamp)
}

/// A stamp of the generated range: never the ceiling or the second below
/// it, where the next edit has no room (the accepted ceiling limit).
fn usable_stamp() -> impl Strategy<Value = u64> {
    prop_oneof![
        NOW - 100..NOW + 100,
        0..=STAMP_CEILING - 2,
        STAMP_CEILING - 12..=STAMP_CEILING - 2,
    ]
}

/// The stamp asked for, relative to the stored one where there is one.
#[derive(Clone, Copy, Debug)]
enum Asked {
    Below(u64),
    Equal,
    Above(u64),
    AboveTheCeiling(u64),
    At(u64),
}

fn asked() -> impl Strategy<Value = Asked> {
    prop_oneof![
        (1..50u64).prop_map(Asked::Below),
        Just(Asked::Equal),
        (1..50u64).prop_map(Asked::Above),
        (1..1_000u64).prop_map(Asked::AboveTheCeiling),
        usable_stamp().prop_map(Asked::At),
    ]
}

fn asked_timestamp(asked: Asked, stored: Option<u64>) -> u64 {
    let base = stored.unwrap_or(NOW);
    match asked {
        Asked::Below(d) => base.saturating_sub(d),
        Asked::Equal => base,
        Asked::Above(d) => base.saturating_add(d).min(STAMP_CEILING - 2),
        Asked::AboveTheCeiling(d) => STAMP_CEILING + d,
        Asked::At(t) => t,
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(48))]

    // @internal
    #[test]
    fn exact_bytes_asked_for_are_sent_under_the_higher_known_stamp(
        stored in proptest::option::of(usable_stamp()),
        asked in asked(),
        asker_is_sender in any::<bool>(),
        by_reply in any::<bool>(),
    ) {
        let clock = frozen_at(NOW);
        let sender = sender_holding(&clock, stored);
        let sender_id = own_id(&sender);
        let stored_before = stored_own_stamp(&sender);
        let asked = FieldStamp {
            timestamp: asked_timestamp(asked, stored),
            device_id: if asker_is_sender { sender_id } else { ASKER },
        };
        let bytes = own_bytes(&sender);
        let sent = if by_reply { reply_of(&sender, asked) } else { burst_of(&sender, asked) }
            .expect("the picture is sent");
        let stored_after = stored_own_stamp(&sender);
        let known = stored_before.max(within_ceiling(Some(asked)));
        sender
            .set_own_avatar(&generate_initials_avatar([10, 200, 90], 32))
            .expect("the next edit");
        let next_edit = stored_own_stamp(&sender).expect("the next edit is stamped");
        let next_bytes = own_bytes(&sender);

        let receiver = engine_at(&clock, "Receiver");
        receiver
            .storage
            .owed_pictures()
            .save_owed(
                &OwedPictureRef {
                    target: PictureTarget::OwnCard,
                    hash: Sha256::digest(&bytes).into(),
                    len: u32::try_from(bytes.len()).expect("a length"),
                    stamp: asked,
                },
                NOW,
            )
            .expect("the receiver owes the picture");
        let took_it = receiver
            .apply_picture_delivery(&PictureTarget::OwnCard, Sha256::digest(&bytes).into(), sent, &bytes)
            .expect("applied");
        let took_next = receiver
            .apply_picture_delivery(
                &PictureTarget::OwnCard,
                Sha256::digest(&next_bytes).into(),
                next_edit,
                &next_bytes,
            )
            .expect("applied");

        prop_assert_eq!(Some(sent), stored_after, "1: the stamp sent is the stamp stored");
        if let Some(known) = known {
            prop_assert_eq!(sent, known, "2: the higher of the stored and the usable asked stamp");
        }
        prop_assert!(sent.timestamp <= STAMP_CEILING, "3: within the ceiling: {:?}", sent);
        prop_assert!(next_edit > sent, "4: the next edit {:?} above {:?}", next_edit, sent);
        prop_assert_eq!((took_it, took_next), (true, true), "5: the receiver takes both");
    }
}

/// Gate-4 red team Codex F1: the joiner chose B after the snapshot named A,
/// and the host, holding A with no stamp stored, builds the burst later. A
/// goes out under the snapshot's stamp, so the joiner keeps B.
// @internal
#[test]
fn a_delayed_burst_of_the_snapshot_picture_does_not_replace_the_joiner_s_choice() {
    const T: u64 = NOW;
    let host = sender_holding(&frozen_at(T + 20), None);
    let a = own_bytes(&host);
    let joiner_clock = frozen_at(T + 10);
    let joiner = engine_at(&joiner_clock, "Joiner");
    let snapshot = OwedPictureRef {
        target: PictureTarget::OwnCard,
        hash: Sha256::digest(&a).into(),
        len: u32::try_from(a.len()).expect("a length"),
        stamp: FieldStamp {
            timestamp: T,
            device_id: own_id(&host),
        },
    };
    joiner
        .storage
        .owed_pictures()
        .save_owed(&snapshot, T)
        .expect("the joiner owes A");
    joiner
        .set_own_avatar(&generate_initials_avatar([10, 200, 90], 32))
        .expect("the joiner chooses B");
    let b = own_bytes(&joiner);

    let item = build_live_picture_item(&host.storage, own_id(&host), &snapshot, T + 20)
        .expect("built")
        .expect("an item");
    let took_a = joiner
        .apply_picture_delivery(&item.target, item.hash, item.stamp, &item.bytes)
        .expect("applied");

    assert_eq!(
        (item.stamp.timestamp, took_a, own_bytes(&joiner) == b),
        (T, false, true),
        "(the burst's stamp, the joiner took A, the joiner holds B)"
    );
}
