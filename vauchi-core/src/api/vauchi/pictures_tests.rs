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

// @internal
#[test]
fn a_burst_picture_with_no_stored_stamp_stays_within_the_ceiling() {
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
        stamp: FieldStamp {
            timestamp: STAMP_CEILING + 1,
            device_id: JOINER,
        },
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
