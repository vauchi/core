// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A picture reply sent with no stamp stored for the picture is sent under
//! a stamp minted above the requested one and stored first
//! (vauchi/private#1486, gate-3 red team `r26120918453947509` Codex F4,
//! Kimi F1): a stamp the requester supplied and the replier did not store
//! would be minted again by the replier's next edit at the same clock, and
//! the requester would refuse that edit as no newer.

use vauchi_core::clock::Clock;
use vauchi_core::sync::{FieldStamp, OwedPictureRef, PictureTarget, SyncItem};

use crate::common::own_devices::{Linked, carry, device_id, linked_then_met, take_journal};
use crate::device_link_pictures_tests::{distinct_avatar, sha256};

/// The hash of `device`'s own picture.
fn own_picture(device: &vauchi_core::Vauchi) -> Option<[u8; 32]> {
    device
        .own_card()
        .expect("card")
        .expect("own card")
        .avatar()
        .map(sha256)
}

/// The stamps of the pictures among `items`.
fn picture_stamps(items: &[SyncItem]) -> Vec<FieldStamp> {
    items
        .iter()
        .filter_map(|item| match item {
            SyncItem::PictureDelivered { stamp, .. } => Some(*stamp),
            _ => None,
        })
        .collect()
}

/// The phone asks the tablet for its own picture, `held`, under `stamp`;
/// the tablet's reply is delivered. Returns the stamps of the reply.
fn ask_and_receive(w: &Linked, held: [u8; 32], len: usize, stamp: FieldStamp) -> Vec<FieldStamp> {
    carry(
        &w.phone,
        &w.tablet,
        vec![SyncItem::PictureRequest {
            requester_device_id: device_id(&w.phone),
            targets: vec![OwedPictureRef {
                target: PictureTarget::OwnCard,
                hash: held,
                len: u32::try_from(len).expect("a picture length"),
                stamp,
            }],
            timestamp: w.relays.clock.unix_seconds(),
        }],
    );
    let reply = take_journal(&w.tablet, &w.phone);
    let stamps = picture_stamps(&reply);
    carry(&w.tablet, &w.phone, reply);
    stamps
}

/// The tablet replaces its picture at the same frozen clock and the edit is
/// delivered. Returns the tablet's new picture.
fn replace_and_deliver(w: &Linked) -> [u8; 32] {
    w.tablet
        .set_own_avatar(&distinct_avatar([10, 200, 90]))
        .expect("second picture");
    let journal = take_journal(&w.tablet, &w.phone);
    carry(&w.tablet, &w.phone, journal);
    own_picture(&w.tablet).expect("the tablet's second picture")
}

/// The tablet holds its first picture; returns its hash and length.
fn first_picture(w: &Linked) -> ([u8; 32], usize) {
    let first = distinct_avatar([90, 10, 200]);
    w.tablet.set_own_avatar(&first).expect("first picture");
    take_journal(&w.tablet, &w.phone);
    (
        own_picture(&w.tablet).expect("the tablet's first picture"),
        first.len(),
    )
}

/// The requested stamp is checked before the reply is carried, so the test
/// fails when the replier ignores it (gate-4 red team Codex F6).
// @internal
#[test]
fn a_picture_edit_after_a_reply_at_a_frozen_clock_reaches_the_requester() {
    let w = linked_then_met();
    let (held, len) = first_picture(&w);
    let key = PictureTarget::OwnCard.conflict_key();
    let sync = w.tablet.storage().sync();
    let mut stamps = sync.load_field_timestamps().expect("stamps");
    stamps.remove(&key);
    sync.save_field_timestamps(&stamps)
        .expect("the stamp is gone");
    let requested = FieldStamp {
        timestamp: w.relays.clock.unix_seconds(),
        device_id: device_id(&w.tablet),
    };

    let replied = ask_and_receive(&w, held, len, requested);
    let replaced = replace_and_deliver(&w);

    assert_eq!(
        (replied, held != replaced, own_picture(&w.phone)),
        (vec![requested], true, Some(replaced)),
        "(stamps of the reply, the second picture differs, the phone's picture)"
    );
}

/// Gate-4 red team `r26120919363559685` Codex F4: the tablet holds its
/// picture under T and the phone owes the same picture under the snapshot's
/// T + 10. The reply goes out under T + 10, stored first, so the tablet's
/// next edit is stamped above what the phone holds and both end on it.
// @internal
#[test]
fn a_reply_raised_to_the_owed_stamp_lets_the_next_edit_reach_the_requester() {
    let w = linked_then_met();
    let (held, len) = first_picture(&w);
    let tablet = device_id(&w.tablet);
    let owed = FieldStamp {
        timestamp: w.relays.clock.unix_seconds() + 10,
        device_id: tablet,
    };
    w.phone
        .storage()
        .owed_pictures()
        .save_owed(
            &OwedPictureRef {
                target: PictureTarget::OwnCard,
                hash: held,
                len: u32::try_from(len).expect("a picture length"),
                stamp: owed,
            },
            w.relays.clock.unix_seconds(),
        )
        .expect("the phone owes the picture");

    let replied = ask_and_receive(&w, held, len, owed);
    let replaced = replace_and_deliver(&w);

    assert_eq!(
        (replied, own_picture(&w.phone), own_picture(&w.tablet)),
        (vec![owed], Some(replaced), Some(replaced)),
        "(stamps of the reply, the phone's picture, the tablet's picture)"
    );
}
