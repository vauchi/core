// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Edge-case, duress (T54), Consult F2/F3/F6, and R11 fairness tests for
//! pictures after device link (vauchi/private#1486 / #1528, Slice 9e).

#![cfg(all(feature = "network-http", feature = "testing"))]

use vauchi_core::api::{AuthMode, DeviceSyncOrchestrator};
use vauchi_core::card::{ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::crypto::SigningKeyPair;
use vauchi_core::exchange::{
    LinkCompletionMessage, open_link_completion, seal_link_ack, seal_link_ack_with_burst,
};
use vauchi_core::notice::session::{BACKGROUND, FAST};
use vauchi_core::notice::stream::{
    KIND_PICTURE_ITEM, KIND_PICTURE_ITEM_PART, KIND_SYNC_ITEM, KIND_SYNC_ITEM_PART,
    is_picture_stream_kind,
};
use vauchi_core::storage::HostLinkCeremonyState;
use vauchi_core::sync::{FieldStamp, PictureTarget, SyncItem};
use zeroize::Zeroizing;

use crate::common::avatars::max_size_avatar;
use crate::common::own_devices::{device_id, orchestrator};
use crate::device_link_pictures_tests::{PictureRig, distinct_avatar, sha256, sync_pair_rounds};

const APP_PASSWORD: &str = "slice9e-app-pin";
const DURESS_PIN: &str = "909090";

// T54 + Consult F5: Duress mode never applies real PictureDelivered to shown
// state, stages a same-length SyncItem::Cover under `duress_cover:picture:own`,
// maps both real and duress-cover pictures to picture stream kinds, and writes
// fixed-slot cohort records identically.
// @scenario: duress_mode :: Owed pictures flow alike under duress
#[test]
fn owed_pictures_flow_alike_under_duress() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    rig.tablet.setup_app_password(APP_PASSWORD).expect("pw");
    rig.tablet
        .setup_duress_pin_with_biometric_unlock(DURESS_PIN)
        .expect("duress pin");

    // Unlock tablet in duress mode.
    assert_eq!(
        rig.tablet.authenticate(DURESS_PIN).expect("auth duress"),
        AuthMode::Duress
    );

    // 1. Receiving a real PictureDelivered under duress MUST be rejected and
    //    must not mutate shown state or real owed rows.
    let applied = rig
        .tablet
        .apply_picture_delivery(
            &PictureTarget::OwnCard,
            sha256(&rig.own_avatar),
            FieldStamp {
                timestamp: now + 5,
                device_id: device_id(&rig.phone),
            },
            &rig.own_avatar,
        )
        .expect("apply in duress");
    assert!(!applied, "duress mode must never apply real pictures");
    assert!(
        rig.tablet
            .list_owed_pictures()
            .expect("duress owed")
            .is_empty()
    );

    // 2. Wire length parity: cover_of a max-size PictureDelivered matches its
    //    raw-binary stream wire length byte-for-byte.
    let max_webp = max_size_avatar();
    let real_item = SyncItem::PictureDelivered {
        target: PictureTarget::OwnCard,
        hash: sha256(&max_webp),
        stamp: FieldStamp {
            timestamp: now,
            device_id: device_id(&rig.phone),
        },
        bytes: max_webp.clone(),
        timestamp: now,
    };
    let cover_item = SyncItem::cover_of(&real_item, |buf| buf.fill(0x5A)).expect("cover");
    let real_wire = real_item.encode_for_stream().expect("real wire");
    let cover_wire = cover_item.encode_for_stream().expect("cover wire");
    assert!(
        real_wire.len() <= 8_600,
        "raw-binary PictureDelivered ({} B) must stay compact (~8.3 KiB)",
        real_wire.len()
    );
    assert_eq!(
        cover_wire.len(),
        real_wire.len(),
        "duress Cover must match real PictureDelivered wire length byte-for-byte"
    );

    // 3. Duress own-avatar edit stages Cover with `duress_cover:picture:own`
    //    (matching picture stream classification).
    let decoy_avatar = distinct_avatar([10, 10, 200]);
    rig.tablet
        .set_own_avatar(&decoy_avatar)
        .expect("duress avatar");

    // Unlock back to Normal: real owed_pictures are STILL intact (duress never
    // touched them!) AND the deferred cover item was staged under
    // `duress_cover:picture:own`.
    assert_eq!(
        rig.tablet.authenticate(APP_PASSWORD).expect("auth normal"),
        AuthMode::Normal
    );
    assert_eq!(
        rig.tablet
            .list_owed_pictures()
            .expect("real owed intact")
            .len(),
        4,
        "duress session must never clear real owed pictures"
    );
    let pending_rows = rig
        .tablet
        .storage()
        .sync()
        .load_all_pending_items()
        .expect("pending rows");
    let for_phone = pending_rows
        .get(&device_id(&rig.phone))
        .cloned()
        .unwrap_or_default();
    let has_picture_cover = for_phone.iter().any(|(key, item, _)| {
        key == "duress_cover:picture:own" && matches!(item, SyncItem::Cover { .. })
    });
    assert!(
        has_picture_cover,
        "duress avatar edit must stage Cover under duress_cover:picture:own"
    );

    // 4. Notice-layer stream kind classification.
    assert!(is_picture_stream_kind(KIND_PICTURE_ITEM));
    assert!(is_picture_stream_kind(KIND_PICTURE_ITEM_PART));
    assert!(!is_picture_stream_kind(KIND_SYNC_ITEM));
    assert!(!is_picture_stream_kind(KIND_SYNC_ITEM_PART));
}

// Consult F2 + F3 + F6: Phone-side removal unblocks joiner OwnCard,
// KIND_ACK vs KIND_ACK_WITH_BURST wire compatibility, and R11 conditional
// half-slot budget checks.
// @internal
#[test]
fn phone_removal_unblocks_joiner_ack_with_burst_and_r11_budget() {
    // 1. Consult F2: Phone removes own picture BEFORE draining -> explicit
    //    removal item clears joiner's OwnCard owed ref and unblocks publishing.
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    let mut phone_card = rig.phone.own_card().expect("own").expect("card");
    phone_card.clear_avatar();
    rig.phone
        .update_own_card(&phone_card)
        .expect("phone clears own avatar");
    let mut orch = orchestrator(&rig.phone);
    let ver = orch.version_vector().get(&device_id(&rig.phone));
    orch.mark_synced(&rig.tablet_id, ver).expect("clear");

    let drained = DeviceSyncOrchestrator::drain_host_owed_pictures(
        rig.phone.storage(),
        &rig.tablet_id,
        now + 10,
    )
    .expect("drain");
    assert_eq!(drained, 4);

    sync_pair_rounds(&rig.relays, &mut rig.phone, &mut rig.tablet, 25);
    assert!(
        !rig.tablet.is_own_picture_owed().expect("unblocked"),
        "explicit removal from phone must clear joiner OwnCard owed ref"
    );
    assert!(
        rig.tablet
            .own_card()
            .expect("own")
            .expect("card")
            .avatar()
            .is_none()
    );

    // 2. Consult F3: KIND_ACK (v1) vs KIND_ACK_WITH_BURST (v3) wire & sig checks.
    let identity_pk = [0x11; 32];
    let dev_id = [0x22; 32];
    let joiner_seed = Zeroizing::new([0x33; 32]);
    let joiner_pk = *SigningKeyPair::from_seed(&joiner_seed)
        .public_key()
        .as_bytes();
    let manifest = vauchi_core::exchange::LinkSnapshotManifest {
        part_count: 1,
        snapshot_uncompressed_len: 200,
        snapshot_compressed_len: 100,
        snapshot_sha256: [0xAB; 32],
        channel_key: [0x44; 32].into(),
        initial_pull_code: "PULL-0".into(),
        completion_code: "COMP-0".into(),
        picture_count: 3,
    };

    let v1_ack = seal_link_ack(&manifest, &identity_pk, &dev_id, &joiner_seed).expect("v1 ack");
    assert_eq!(
        open_link_completion(&manifest, &identity_pk, &dev_id, &joiner_pk, &v1_ack)
            .expect("open v1"),
        LinkCompletionMessage::Ack {
            device_id: dev_id,
            snapshot_sha256: [0xAB; 32],
            burst_offers: Vec::new(),
        }
    );

    let offers = vec!["BURST-OFFER-1".to_string(), "BURST-OFFER-2".to_string()];
    let v3_ack = seal_link_ack_with_burst(&manifest, &identity_pk, &dev_id, &joiner_seed, &offers)
        .expect("v3 ack");
    assert_eq!(
        open_link_completion(&manifest, &identity_pk, &dev_id, &joiner_pk, &v3_ack)
            .expect("open v3"),
        LinkCompletionMessage::Ack {
            device_id: dev_id,
            snapshot_sha256: [0xAB; 32],
            burst_offers: offers.clone(),
        }
    );

    let mut tampered = v3_ack.clone();
    let mid = tampered.len() / 2;
    tampered[mid] ^= 0xFF;
    assert!(open_link_completion(&manifest, &identity_pk, &dev_id, &joiner_pk, &tampered).is_err());

    let empty_offers_ack =
        seal_link_ack_with_burst(&manifest, &identity_pk, &dev_id, &joiner_seed, &[])
            .expect("empty offers delegates to v1 ack");
    assert_eq!(
        open_link_completion(
            &manifest,
            &identity_pk,
            &dev_id,
            &joiner_pk,
            &empty_offers_ack
        )
        .expect("open delegated v1"),
        LinkCompletionMessage::Ack {
            device_id: dev_id,
            snapshot_sha256: [0xAB; 32],
            burst_offers: Vec::new(),
        }
    );
    assert!(
        seal_link_ack_with_burst(
            &manifest,
            &identity_pk,
            &dev_id,
            &joiner_seed,
            &["A".into(), "B".into(), "C".into()],
        )
        .is_err()
    );

    // 3. Consult F6 / R11: FAST mode has 2 content slots (half-cap = 1),
    //    BACKGROUND mode has 5 content slots (half-cap = 2).
    assert_eq!(FAST.contents, 2);
    assert_eq!((FAST.contents / 2).max(1), 1);
    assert_eq!(BACKGROUND.contents, 5);
    assert_eq!((BACKGROUND.contents / 2).max(1), 2);
}

// R11 fairness + stream delivery measurement: verifies that non-picture stream
// items are never starved by a picture backlog, and measures how many sync
// rounds owed pictures take over FAST (2-slot) stream ticks.
// @internal
#[test]
fn r11_mixed_traffic_never_starves_non_picture_edits_and_measures_stream_remainder() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    crate::common::own_devices::warm_own_device_channel(
        &rig.relays,
        &mut rig.phone,
        &mut rig.tablet,
    );

    let drained =
        DeviceSyncOrchestrator::drain_host_owed_pictures(rig.phone.storage(), &rig.tablet_id, now)
            .expect("drain");
    assert_eq!(drained, 4);

    rig.phone
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Urgent",
            "+41 79 999 00 00",
            now + 1,
        ))
        .expect("add urgent text field");

    sync_pair_rounds(&rig.relays, &mut rig.phone, &mut rig.tablet, 2);

    let tablet_own = rig.tablet.own_card().expect("own").expect("card");
    assert!(
        tablet_own
            .fields()
            .iter()
            .any(|f| f.value() == "+41 79 999 00 00"),
        "R11: non-picture text edit must arrive immediately even behind picture backlog"
    );

    let mut extra_rounds = 0usize;
    while !rig.tablet.list_owed_pictures().expect("owed").is_empty() && extra_rounds < 25 {
        sync_pair_rounds(&rig.relays, &mut rig.phone, &mut rig.tablet, 1);
        extra_rounds += 1;
    }
    assert!(
        rig.tablet.list_owed_pictures().expect("owed").is_empty(),
        "all 4 pictures must complete within bounded stream rounds (took {} extra)",
        extra_rounds
    );
    let host_rec = rig
        .phone
        .storage()
        .device_link_ceremony()
        .load_host_ceremony(&rig.tablet_id)
        .expect("load")
        .expect("record");
    assert_eq!(host_rec.state, HostLinkCeremonyState::Acknowledged);
}
