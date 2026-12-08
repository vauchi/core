// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Pictures after device link (vauchi/private#1486 / #1528, Slice 9e):
//! - T49: stripped snapshot -> stream delivers own, group, contact, imported pictures
//! - T50: owed picture on tablet never removes phone's picture on edits
//! - T51: newer contact card wins over an owed picture
//! - T52: tablet publishes no own card while its own picture is owed
//! - T53: phone removed before pictures -> tablet keeps initials and asks sibling
//! - T54: duress mode never drains/applies real pictures, cover length & class match
//! - T65: B supersedes A (even in same second), text edits route through phone
//! - T69: phone gone before own picture -> pick one or continue without unblocks
//! - Storage rekey coverage (`owed_pictures` + `host_link_owed_pictures`)
//! - Consult F1–F6 invariants, wire cost, and R11 conditional half-slot fairness.

#![cfg(all(feature = "network-http", feature = "testing"))]

use sha2::{Digest, Sha256};
use vauchi_core::Vauchi;
use vauchi_core::api::{DeviceSyncOrchestrator, LinkAdoptOutcome};
use vauchi_core::avatar::generate_initials_avatar;
use vauchi_core::card::{ContactCard, ContactField, FieldType};
use vauchi_core::clock::Clock as _;
use vauchi_core::contact::{Contact, ImportSource};
use vauchi_core::crypto::SymmetricKey;
use vauchi_core::exchange::{
    DeviceLinkQR, DeviceLinkResponder, ProximityProof, open_part, reassemble_snapshot,
};
use vauchi_core::storage::Storage;
use vauchi_core::sync::{FieldStamp, OwedPictureRef, PictureTarget};

use crate::common::cohort_relay::{Met, cohort_meet};
use crate::common::own_devices::device_id;
use crate::common::relay_installs::{Install, Relays, sync};
use crate::common::signed_gateway::NOW;

pub(crate) fn distinct_avatar(rgb: [u8; 3]) -> Vec<u8> {
    generate_initials_avatar(rgb, 32)
}

pub(crate) fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn make_imported_contact(name: &str, avatar: Vec<u8>, now: u64) -> Contact {
    let mut card = ContactCard::new(name);
    card.add_field(ContactField::new(
        FieldType::Email,
        "Work",
        "imp@example.test",
        now,
    ))
    .expect("field");
    card.set_avatar(avatar).expect("avatar");
    Contact::from_import(
        "imp-clara-1".into(),
        card,
        ImportSource::VcardFile,
        Some("uid-imp-1".into()),
        now,
    )
}

/// Runs the real Slice 9a/9b/9e channel-link protocol between `host` and
/// `joiner`: strips all pictures into `owed_pictures` + `host_link_owed_pictures`,
/// adopts the stripped snapshot on `joiner`, and acknowledges on `host` (which
/// activates the joiner and its `host_link_owed_pictures`, without delivering
/// any pictures yet).
fn link_via_channel_without_pictures(
    host: &Vauchi,
    joiner: &mut Vauchi,
    device_name: &str,
    now: u64,
) -> ([u8; 32], usize) {
    let initiator = host.device_link_initiator().expect("initiator");
    let qr = initiator.qr();
    let scanned = DeviceLinkQR::from_data_string(&qr.to_data_string()).expect("qr");
    let mut responder =
        DeviceLinkResponder::from_qr(scanned, device_name.into(), now).expect("responder");
    let encrypted_req = responder.create_request(now).expect("request");
    let (confirmation, request) = initiator
        .prepare_confirmation(&encrypted_req)
        .expect("prepare");
    let proof =
        ProximityProof::manual_confirmation(qr.link_key(), &confirmation.confirmation_code, now);

    let finalized = DeviceSyncOrchestrator::finalize_device_link_channel(
        host.storage(),
        &initiator,
        &request,
        &proof,
        now,
        "PULL-0".into(),
        "COMP-0".into(),
    )
    .expect("finalize channel");

    let tablet_id = *finalized.device_info.device_id();
    let picture_count = finalized.prepared_parts.manifest().picture_count as usize;

    // Reassemble stripped snapshot from parts (exactly what joiner pulls).
    let control = responder
        .process_control_response(&finalized.encrypted_control_response)
        .expect("process control");
    let mut chunks = Vec::new();
    for idx in 0..finalized.prepared_parts.part_count() {
        let sealed = finalized
            .prepared_parts
            .seal_part(idx, None)
            .expect("seal part");
        let (chunk, _) = open_part(control.manifest(), idx, &sealed).expect("open part");
        chunks.push(chunk);
    }
    let payload_bytes =
        reassemble_snapshot(control.manifest(), &chunks).expect("reassemble snapshot");
    let payload = vauchi_core::sync::DeviceSyncPayload::from_compact_bytes(&payload_bytes)
        .expect("decode compact v3 snapshot");
    let payload_json = payload.to_json();
    let link_response = control.into_device_link_response(payload_json);

    let outcome = joiner
        .adopt_device_link_response_with_digest(
            &link_response,
            device_name.into(),
            finalized.prepared_parts.manifest().snapshot_sha256,
        )
        .expect("adopt");
    assert_eq!(outcome, LinkAdoptOutcome::Adopted);

    DeviceSyncOrchestrator::mark_link_ceremony_releasing(host.storage(), &tablet_id, now)
        .expect("releasing");
    DeviceSyncOrchestrator::mark_link_ceremony_released(host.storage(), &tablet_id, false, now)
        .expect("released");
    let acked = DeviceSyncOrchestrator::acknowledge_link_ceremony(host.storage(), &tablet_id, now)
        .expect("ack");
    assert!(acked, "host ceremony must activate on Ack");

    (tablet_id, picture_count)
}

/// Syncs `a` and `b` back and forth for `rounds` full cohort rounds through
/// `relays`, delivering every written cohort record between turns.
pub(crate) fn sync_pair_rounds(relays: &Relays, a: &mut Vauchi, b: &mut Vauchi, rounds: usize) {
    for _ in 0..rounds {
        let m1 = relays.mark();
        sync(a);
        relays.deliver_since(m1);
        let m2 = relays.mark();
        sync(b);
        relays.deliver_since(m2);
    }
}

/// Sets up Alice's phone (with own avatar, a group with avatar override, Bob
/// with avatar, and an imported contact with avatar), links a tablet via the
/// real channel without delivering pictures yet, and returns everything.
pub(crate) struct PictureRig {
    pub(crate) relays: Relays,
    pub(crate) phone: Vauchi,
    pub(crate) tablet: Vauchi,
    pub(crate) bob: Vauchi,
    pub(crate) met: Met,
    pub(crate) group_id: String,
    pub(crate) imported_id: String,
    pub(crate) own_avatar: Vec<u8>,
    pub(crate) group_avatar: Vec<u8>,
    pub(crate) bob_avatar: Vec<u8>,
    pub(crate) imported_avatar: Vec<u8>,
    pub(crate) tablet_id: [u8; 32],
    _installs: [Install; 3],
}

impl PictureRig {
    pub(crate) fn new() -> Self {
        let relays = Relays::start();
        let installs = [Install::new(), Install::new(), Install::new()];
        let [mut phone, mut tablet, mut bob] = installs.each_ref().map(|i| i.open(&relays));
        let now = relays.clock.unix_seconds();

        phone.create_identity("Alice").expect("alice");
        bob.create_identity("Bob").expect("bob");

        let own_avatar = distinct_avatar([220, 60, 60]);
        let group_avatar = distinct_avatar([60, 180, 75]);
        let bob_avatar = distinct_avatar([60, 100, 220]);
        let imported_avatar = distinct_avatar([210, 150, 40]);

        phone.set_own_avatar(&own_avatar).expect("own avatar");
        bob.set_own_avatar(&bob_avatar).expect("bob avatar");
        let own_avatar = phone
            .own_card()
            .expect("own")
            .expect("card")
            .avatar()
            .expect("normalized own avatar")
            .to_vec();
        let bob_avatar = bob
            .own_card()
            .expect("bob own")
            .expect("card")
            .avatar()
            .expect("normalized bob avatar")
            .to_vec();

        let met = cohort_meet(&phone, &bob, now);

        let group = phone.create_group("Family").expect("group");
        let group_id = group.id().to_string();
        phone
            .set_group_avatar_override(&group_id, Some(group_avatar.as_slice()))
            .expect("group avatar");
        let group_avatar = phone
            .get_group(&group_id)
            .expect("group")
            .avatar_override()
            .expect("normalized group avatar")
            .to_vec();

        let imported = make_imported_contact("Clara", imported_avatar, now);
        let imported_avatar = imported
            .card()
            .avatar()
            .expect("normalized imported avatar")
            .to_vec();
        let imported_id = imported.id().to_string();
        phone
            .storage()
            .contacts()
            .save_contact(&imported)
            .expect("save imported");

        let (tablet_id, picture_count) =
            link_via_channel_without_pictures(&phone, &mut tablet, "Tablet", now);
        assert_eq!(picture_count, 4, "snapshot must reference all 4 pictures");

        Self {
            relays,
            phone,
            tablet,
            bob,
            met,
            group_id,
            imported_id,
            own_avatar,
            group_avatar,
            bob_avatar,
            imported_avatar,
            tablet_id,
            _installs: installs,
        }
    }
}

/// Syncs `phone` and `bob` until Bob has learned and pinned `tablet_id`
/// via the `0x05` cohort registry push (without draining `phone`'s owed
/// pictures to `tablet`).
fn deliver_two_device_registry_to_bob(rig: &mut PictureRig) {
    for _ in 0..12 {
        let mp = rig.relays.mark();
        sync(&mut rig.phone);
        rig.relays.deliver_since(mp);
        let mb = rig.relays.mark();
        sync(&mut rig.bob);
        rig.relays.deliver_since(mb);
        if rig
            .bob
            .notice_peer_devices(&rig.met.a_at_b)
            .expect("bob peers")
            .contains(&rig.tablet_id)
        {
            return;
        }
    }
    panic!("Bob never pinned Tablet after 12 phone<->bob rounds");
}

// T49: Every picture stripped from the link snapshot arrives over the
// own-device stream and is shown on the tablet.
// @scenario: device_management :: Pictures arrive after device link
#[test]
fn the_tablet_shows_every_picture_once_the_stream_delivered_them() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    // Immediately after snapshot adoption, every picture is absent and owed in
    // canonical priority order: OwnCard -> Group -> Contact -> ImportedContact.
    let owed = rig.tablet.list_owed_pictures().expect("owed");
    assert_eq!(owed.len(), 4);
    assert_eq!(owed[0].target, PictureTarget::OwnCard);
    assert_eq!(owed[1].target, PictureTarget::Group(rig.group_id.clone()));
    assert_eq!(
        owed[2].target,
        PictureTarget::Contact(rig.met.b_at_a.clone())
    );
    assert_eq!(
        owed[3].target,
        PictureTarget::ImportedContact(rig.imported_id.clone())
    );
    assert!(
        rig.tablet
            .own_card()
            .expect("own")
            .expect("card")
            .avatar()
            .is_none()
    );
    assert!(
        rig.tablet
            .get_group(&rig.group_id)
            .expect("group")
            .avatar_override()
            .is_none()
    );
    assert!(
        rig.tablet
            .get_contact(&rig.met.b_at_a)
            .expect("bob")
            .expect("exists")
            .card()
            .avatar()
            .is_none()
    );
    assert!(
        rig.tablet
            .get_contact(&rig.imported_id)
            .expect("imp")
            .expect("exists")
            .card()
            .avatar()
            .is_none()
    );

    // Drain host owed pictures onto the own-device stream (stream fallback).
    let drained =
        DeviceSyncOrchestrator::drain_host_owed_pictures(rig.phone.storage(), &rig.tablet_id, now)
            .expect("drain");
    assert_eq!(drained, 4);

    // Run own-device cohort rounds until Rule E epoch-1 + all 4 pictures arrive.
    sync_pair_rounds(&rig.relays, &mut rig.phone, &mut rig.tablet, 25);

    assert!(
        rig.tablet.list_owed_pictures().expect("owed").is_empty(),
        "all 4 owed pictures must be settled"
    );
    assert_eq!(
        rig.tablet.own_card().expect("own").expect("card").avatar(),
        Some(rig.own_avatar.as_slice())
    );
    assert_eq!(
        rig.tablet
            .get_group(&rig.group_id)
            .expect("group")
            .avatar_override(),
        Some(rig.group_avatar.as_slice())
    );
    assert_eq!(
        rig.tablet
            .get_contact(&rig.met.b_at_a)
            .expect("bob")
            .expect("exists")
            .card()
            .avatar(),
        Some(rig.bob_avatar.as_slice())
    );
    assert_eq!(
        rig.tablet
            .get_contact(&rig.imported_id)
            .expect("imp")
            .expect("exists")
            .card()
            .avatar(),
        Some(rig.imported_avatar.as_slice())
    );
}

// T50: Editing a group, own card, or imported contact on a tablet that still
// owes those pictures never removes the phone's stored pictures.
// @scenario: device_management :: Owed pictures survive sibling edits
#[test]
fn a_picture_owed_on_the_tablet_never_removes_the_picture_on_the_phone() {
    let mut rig = PictureRig::new();

    // Clear host_link_owed_pictures so phone doesn't deliver pictures during
    // this test; we want the tablet's edits to arrive on phone BEFORE pictures.
    rig.phone
        .storage()
        .owed_pictures()
        .clear_host_owed_for_device(&rig.tablet_id)
        .expect("clear host debt");

    // Tablet edits group name, own display name + bio + field, and imported
    // contact field while all 4 pictures are still owed.
    rig.tablet
        .rename_group(&rig.group_id, "Close Family")
        .expect("rename group");
    rig.tablet
        .update_display_name("Alice Updated")
        .expect("rename own");
    let mut own = rig.tablet.own_card().expect("own").expect("card");
    assert!(own.avatar().is_none(), "tablet still owes own avatar");
    own.set_bio("Lives in Bern").expect("bio");
    rig.tablet.update_own_card(&own).expect("update own card");
    rig.tablet
        .add_own_field(ContactField::new(
            FieldType::Phone,
            "Mobile",
            "+41 79 111 22 33",
            rig.relays.clock.unix_seconds(),
        ))
        .expect("add own field");
    rig.tablet
        .add_imported_contact_field(
            &rig.imported_id,
            FieldType::Phone,
            "Office",
            "+41 44 000 00 00",
        )
        .expect("edit imported contact");

    // Sync tablet -> phone (Rule E epoch-1 handshake + all 5 edits).
    sync_pair_rounds(&rig.relays, &mut rig.tablet, &mut rig.phone, 15);

    // Every picture on the phone MUST remain intact.
    let phone_own = rig.phone.own_card().expect("own").expect("card");
    assert_eq!(phone_own.avatar(), Some(rig.own_avatar.as_slice()));
    assert_eq!(phone_own.display_name(), "Alice Updated");
    assert_eq!(phone_own.bio(), Some("Lives in Bern"));
    assert!(
        phone_own
            .fields()
            .iter()
            .any(|f| f.value() == "+41 79 111 22 33")
    );

    let phone_group = rig.phone.get_group(&rig.group_id).expect("group");
    assert_eq!(phone_group.name(), "Close Family");
    assert_eq!(
        phone_group.avatar_override(),
        Some(rig.group_avatar.as_slice())
    );

    let phone_imp = rig
        .phone
        .get_contact(&rig.imported_id)
        .expect("imp")
        .expect("exists");
    assert_eq!(
        phone_imp.card().avatar(),
        Some(rig.imported_avatar.as_slice())
    );
    assert!(
        phone_imp
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "+41 44 000 00 00")
    );
}

// T51: A newer card from Bob clears the tablet's owed reference for Bob, and a
// late PictureDelivered carrying the older avatar is dropped.
// @scenario: device_management :: Newer contact card wins over owed picture
#[test]
fn a_newer_card_wins_over_an_owed_picture() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    // Let Phone push Alice's 2-device registry (0x05) to Bob so Bob addresses
    // the Tablet directly, without draining Phone's pictures.
    deliver_two_device_registry_to_bob(&mut rig);

    // Bob updates his card with a brand-new avatar B and pushes it directly
    // (a signed card with avatar spans >2 FAST content slots, so run 5 rounds).
    let bob_avatar_b_raw = distinct_avatar([15, 200, 210]);
    rig.bob
        .set_own_avatar(&bob_avatar_b_raw)
        .expect("bob avatar B");
    let bob_avatar_b = rig
        .bob
        .own_card()
        .expect("bob own")
        .expect("card")
        .avatar()
        .expect("normalized bob avatar B")
        .to_vec();
    sync_pair_rounds(&rig.relays, &mut rig.bob, &mut rig.tablet, 5);

    // Tablet now shows Bob's newer avatar B and no longer owes Contact(Bob).
    assert_eq!(
        rig.tablet
            .get_contact(&rig.met.b_at_a)
            .expect("bob")
            .expect("exists")
            .card()
            .avatar(),
        Some(bob_avatar_b.as_slice())
    );
    let owed = rig.tablet.list_owed_pictures().expect("owed");
    assert!(
        !owed
            .iter()
            .any(|o| o.target == PictureTarget::Contact(rig.met.b_at_a.clone())),
        "newer direct card from Bob must clear owed picture ref"
    );

    // Late arrival of Bob's old avatar A (from host snapshot) MUST be dropped.
    let stale_applied = rig
        .tablet
        .apply_picture_delivery(
            &PictureTarget::Contact(rig.met.b_at_a.clone()),
            sha256(&rig.bob_avatar),
            FieldStamp {
                timestamp: now + 100,
                device_id: device_id(&rig.phone),
            },
            &rig.bob_avatar,
        )
        .expect("apply stale");
    assert!(
        !stale_applied,
        "late owed delivery after newer card must drop"
    );
    assert_eq!(
        rig.tablet
            .get_contact(&rig.met.b_at_a)
            .expect("bob")
            .expect("exists")
            .card()
            .avatar(),
        Some(bob_avatar_b.as_slice())
    );
}

// T52: While the tablet owes its own picture, it publishes no own card to
// contacts; once the picture arrives, it publishes the complete card.
// @scenario: device_management :: Tablet waits for own picture before publishing
#[test]
fn the_tablet_publishes_no_own_card_while_its_own_picture_is_owed() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    // Propagate Alice's 2-device registry to Bob while phone stays quiet on pictures.
    deliver_two_device_registry_to_bob(&mut rig);

    assert!(rig.tablet.is_own_picture_owed().expect("owed"));

    // Tablet adds a visible field while phone stays offline and tablet syncs directly.
    let field = ContactField::new(FieldType::Email, "Tablet", "tab@example.test", now);
    let field_id = field.id().to_string();
    rig.tablet.add_own_field(field).expect("add field");
    rig.tablet
        .set_field_shown(&field_id, true)
        .expect("show field");
    let m_tab = rig.relays.mark();
    sync(&mut rig.tablet);
    rig.relays.deliver_since(m_tab);
    let m_bob = rig.relays.mark();
    sync(&mut rig.bob);
    rig.relays.deliver_since(m_bob);

    // Bob MUST NOT receive a pictureless card from the tablet.
    let alice_at_bob = rig
        .bob
        .get_contact(&rig.met.a_at_b)
        .expect("alice")
        .expect("exists");
    assert_eq!(
        alice_at_bob.card().avatar(),
        Some(rig.own_avatar.as_slice()),
        "Bob must keep Alice's picture (tablet must not publish without it)"
    );
    assert!(
        !alice_at_bob
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "tab@example.test"),
        "tablet must not publish own card to Bob while own picture is owed"
    );

    // Deliver the own picture directly (simulating burst/stream delivery).
    let applied = rig
        .tablet
        .apply_picture_delivery(
            &PictureTarget::OwnCard,
            sha256(&rig.own_avatar),
            FieldStamp {
                timestamp: now,
                device_id: device_id(&rig.phone),
            },
            &rig.own_avatar,
        )
        .expect("apply own picture");
    assert!(applied);
    assert!(!rig.tablet.is_own_picture_owed().expect("settled"));

    // Now the tablet publishes the complete card (avatar + field) to Bob!
    sync_pair_rounds(&rig.relays, &mut rig.tablet, &mut rig.bob, 5);

    let alice_after = rig
        .bob
        .get_contact(&rig.met.a_at_b)
        .expect("alice")
        .expect("exists");
    assert_eq!(alice_after.card().avatar(), Some(rig.own_avatar.as_slice()));
    assert!(
        alice_after
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "tab@example.test")
    );
}

// T53 + Consult F1: Phone is removed before delivering any pictures; the tablet
// keeps initials, asks a remaining sibling (Laptop) via PictureRequest, and
// Laptop delivers the exact owed picture even if Laptop's stamp predates the
// snapshot fallback stamp.
// @scenario: device_management :: Remaining sibling delivers owed pictures when phone leaves
#[test]
fn a_tablet_whose_phone_left_before_the_pictures_keeps_initials_and_asks_a_remaining_device() {
    let relays = Relays::start();
    let installs = [Install::new(), Install::new(), Install::new()];
    let [mut phone, mut laptop, mut tablet] = installs.each_ref().map(|i| i.open(&relays));
    let now = relays.clock.unix_seconds();

    phone.create_identity("Alice").expect("alice");
    let own_avatar = distinct_avatar([180, 50, 180]);
    let group_avatar = distinct_avatar([50, 180, 180]);
    phone.set_own_avatar(&own_avatar).expect("own avatar");
    let own_avatar = phone
        .own_card()
        .expect("own")
        .expect("card")
        .avatar()
        .expect("normalized own")
        .to_vec();
    let group = phone.create_group("Work").expect("group");
    let group_id = group.id().to_string();
    phone
        .set_group_avatar_override(&group_id, Some(group_avatar.as_slice()))
        .expect("group avatar");
    let group_avatar = phone
        .get_group(&group_id)
        .expect("group")
        .avatar_override()
        .expect("normalized group")
        .to_vec();

    // 1. Link Laptop first and deliver all pictures to Laptop so Laptop holds them.
    let (laptop_id, pic_count_1) =
        link_via_channel_without_pictures(&phone, &mut laptop, "Laptop", now);
    assert_eq!(pic_count_1, 2);
    DeviceSyncOrchestrator::drain_host_owed_pictures(phone.storage(), &laptop_id, now)
        .expect("drain to laptop");
    sync_pair_rounds(&relays, &mut phone, &mut laptop, 20);
    assert!(laptop.list_owed_pictures().expect("laptop owed").is_empty());
    assert_eq!(
        laptop.own_card().expect("own").expect("card").avatar(),
        Some(own_avatar.as_slice())
    );

    // 2. Advance clock so Phone's snapshot fallback stamp for Tablet is newer
    //    than Laptop's local stamp (tests Consult F1 exact-hash settlement!).
    relays.clock.advance(std::time::Duration::from_secs(120));
    let link2_now = relays.clock.unix_seconds();
    let (_tablet_id, pic_count_2) =
        link_via_channel_without_pictures(&phone, &mut tablet, "Tablet", link2_now);
    assert_eq!(pic_count_2, 2);

    // Ensure Laptop learns the registry listing Tablet (as happens when Phone
    // syncs registry), then Phone is revoked BEFORE delivering pictures to Tablet.
    let phone_id = device_id(&phone);
    let mut reg = phone
        .storage()
        .device()
        .load_device_registry()
        .expect("reg")
        .expect("exists");
    reg.revoke_device(
        &phone_id,
        phone.identity().expect("id").signing_keypair(),
        link2_now + 1,
    )
    .expect("revoke phone");
    laptop
        .storage()
        .device()
        .save_device_registry(&reg)
        .expect("save reg on laptop");
    tablet
        .storage()
        .device()
        .save_device_registry(&reg)
        .expect("save reg on tablet");

    // Tablet currently keeps initials (both pictures absent and owed).
    assert!(
        tablet
            .own_card()
            .expect("own")
            .expect("card")
            .avatar()
            .is_none()
    );
    assert_eq!(tablet.list_owed_pictures().expect("owed").len(), 2);
    assert!(
        !tablet
            .own_picture_owed_without_siblings()
            .expect("laptop remains")
    );

    // 3. Tablet syncs with Laptop ONLY (Phone is gone). Tablet emits
    //    PictureRequest -> Laptop answers with targeted PictureDelivered ->
    //    Tablet settles both pictures!
    sync_pair_rounds(&relays, &mut tablet, &mut laptop, 25);

    assert!(
        tablet.list_owed_pictures().expect("owed").is_empty(),
        "Laptop must satisfy Tablet's PictureRequest"
    );
    assert_eq!(
        tablet.own_card().expect("own").expect("card").avatar(),
        Some(own_avatar.as_slice())
    );
    assert_eq!(
        tablet
            .get_group(&group_id)
            .expect("group")
            .avatar_override(),
        Some(group_avatar.as_slice())
    );
}

// T65 + Consult F1 & F4: B replaces A even within the same second, and own-card
// text edits (display name, bio, fields) on a tablet still owing its own
// picture reach contacts through the phone with the phone's picture intact.
// @scenario: device_management :: Replaced own picture supersedes owed and text edits route through phone
#[test]
fn a_replaced_own_picture_supersedes_the_owed_one_and_a_text_edit_still_reaches_contacts() {
    let mut rig = PictureRig::new();
    let now = rig.relays.clock.unix_seconds();

    // Clear host debt so we control delivery order explicitly.
    rig.phone
        .storage()
        .owed_pictures()
        .clear_host_owed_for_device(&rig.tablet_id)
        .expect("clear debt");

    // Within the SAME second `now` (Consult F1!), Phone replaces A -> B.
    let avatar_b_raw = distinct_avatar([250, 200, 20]);
    rig.phone
        .set_own_avatar(&avatar_b_raw)
        .expect("replace A -> B");
    let avatar_b = rig
        .phone
        .own_card()
        .expect("own")
        .expect("card")
        .avatar()
        .expect("normalized B")
        .to_vec();

    // Simultaneously, Tablet edits display name, bio, and adds a field while
    // still owing own picture A (Consult F4 / OQ15).
    rig.tablet
        .update_display_name("Alice B")
        .expect("update display name");
    let mut t_card = rig.tablet.own_card().expect("own").expect("card");
    t_card.set_bio("Bio from tablet").expect("bio");
    rig.tablet.update_own_card(&t_card).expect("update bio");
    let desk_field = ContactField::new(FieldType::Phone, "Desk", "+41 31 555 66 77", now);
    let desk_id = desk_field.id().to_string();
    rig.tablet.add_own_field(desk_field).expect("add field");
    rig.tablet
        .set_field_shown(&desk_id, true)
        .expect("show desk field");

    // Sync Tablet <-> Phone (Rule E epoch-1 + text edits + picture B), then Phone -> Bob.
    sync_pair_rounds(&rig.relays, &mut rig.tablet, &mut rig.phone, 20);
    let m_p = rig.relays.mark();
    sync(&mut rig.phone);
    rig.relays.deliver_since(m_p);
    let m_b = rig.relays.mark();
    sync(&mut rig.bob);
    rig.relays.deliver_since(m_b);

    // 1. Bob sees ALL of Tablet's text edits AND Phone's replacement picture B!
    let alice_at_bob = rig
        .bob
        .get_contact(&rig.met.a_at_b)
        .expect("alice")
        .expect("exists");
    assert_eq!(alice_at_bob.card().display_name(), "Alice B");
    assert_eq!(alice_at_bob.card().bio(), Some("Bio from tablet"));
    assert!(
        alice_at_bob
            .card()
            .fields()
            .iter()
            .any(|f| f.value() == "+41 31 555 66 77")
    );
    assert_eq!(alice_at_bob.card().avatar(), Some(avatar_b.as_slice()));

    // 2. Tablet settled OwnCard with B (even in the same second!) and rejects a
    //    late stale delivery of A.
    assert!(!rig.tablet.is_own_picture_owed().expect("settled"));
    assert_eq!(
        rig.tablet.own_card().expect("own").expect("card").avatar(),
        Some(avatar_b.as_slice())
    );
    let late_a = rig
        .tablet
        .apply_picture_delivery(
            &PictureTarget::OwnCard,
            sha256(&rig.own_avatar),
            FieldStamp {
                timestamp: now,
                device_id: device_id(&rig.phone),
            },
            &rig.own_avatar,
        )
        .expect("late A");
    assert!(!late_a, "stale A must never overwrite B");
    assert_eq!(
        rig.tablet.own_card().expect("own").expect("card").avatar(),
        Some(avatar_b.as_slice())
    );
}

// T69: When the phone is removed before the tablet receives its own picture,
// the tablet refuses to publish until the person either picks a new picture or
// chooses to continue without one.
// @scenario: device_management :: Resolution when phone left before own picture
#[test]
fn a_tablet_whose_phone_left_before_its_own_picture_publishes_once_the_person_picks_one_or_goes_on_without()
 {
    for pick_new_picture in [true, false] {
        let mut rig = PictureRig::new();
        let now = rig.relays.clock.unix_seconds();

        // Let Bob learn about Tablet, then revoke Phone before any picture
        // arrives on Tablet.
        deliver_two_device_registry_to_bob(&mut rig);

        let phone_id = device_id(&rig.phone);
        let mut reg = rig
            .phone
            .storage()
            .device()
            .load_device_registry()
            .expect("reg")
            .expect("exists");
        reg.revoke_device(
            &phone_id,
            rig.phone.identity().expect("id").signing_keypair(),
            now + 1,
        )
        .expect("revoke phone");
        rig.tablet
            .storage()
            .device()
            .save_device_registry(&reg)
            .expect("save reg");

        assert!(
            rig.tablet
                .own_picture_owed_without_siblings()
                .expect("without siblings"),
            "tablet must detect own picture owed with no remaining siblings"
        );

        // Text edit before resolving stays unpublished.
        let res_field = ContactField::new(
            FieldType::Email,
            "Resolved",
            "resolved@example.test",
            now + 2,
        );
        let res_id = res_field.id().to_string();
        rig.tablet.add_own_field(res_field).expect("add field");
        rig.tablet
            .set_field_shown(&res_id, true)
            .expect("show resolved field");
        let m_pre = rig.relays.mark();
        sync(&mut rig.tablet);
        rig.relays.deliver_since(m_pre);
        let m_bob_pre = rig.relays.mark();
        sync(&mut rig.bob);
        rig.relays.deliver_since(m_bob_pre);
        assert!(
            !rig.bob
                .get_contact(&rig.met.a_at_b)
                .expect("alice")
                .expect("exists")
                .card()
                .fields()
                .iter()
                .any(|f| f.value() == "resolved@example.test"),
            "tablet must not publish before resolution (pick_new_picture={pick_new_picture})"
        );

        // Resolve via either picking a new picture or continuing without one.
        let new_avatar_raw = distinct_avatar([40, 210, 120]);
        let expected_avatar = if pick_new_picture {
            rig.tablet
                .set_own_avatar(&new_avatar_raw)
                .expect("pick new");
            Some(
                rig.tablet
                    .own_card()
                    .expect("own")
                    .expect("card")
                    .avatar()
                    .expect("normalized new")
                    .to_vec(),
            )
        } else {
            rig.tablet
                .continue_without_own_picture()
                .expect("continue without");
            None
        };
        assert!(!rig.tablet.is_own_picture_owed().expect("resolved"));

        sync_pair_rounds(&rig.relays, &mut rig.tablet, &mut rig.bob, 5);

        let alice_at_bob = rig
            .bob
            .get_contact(&rig.met.a_at_b)
            .expect("alice")
            .expect("exists");
        assert!(
            alice_at_bob
                .card()
                .fields()
                .iter()
                .any(|f| f.value() == "resolved@example.test"),
            "card must publish after resolution (pick_new_picture={pick_new_picture})"
        );
        assert_eq!(alice_at_bob.card().avatar(), expected_avatar.as_deref());
    }
}

// Rekey coverage for `owed_pictures` and `host_link_owed_pictures`
// (referenced in `rekey_all_columns_tests.rs::COVERED_ELSEWHERE`).
// @internal
#[test]
fn owed_pictures_survive_storage_rekey() {
    let key1 = SymmetricKey::generate();
    let mut storage = Storage::in_memory(key1).expect("storage");

    let refs = vec![
        OwedPictureRef {
            target: PictureTarget::OwnCard,
            hash: [0x11; 32],
            len: 2048,
            stamp: FieldStamp {
                timestamp: NOW,
                device_id: [0xAA; 32],
            },
        },
        OwedPictureRef {
            target: PictureTarget::Group("g-1".into()),
            hash: [0x22; 32],
            len: 1024,
            stamp: FieldStamp {
                timestamp: NOW + 1,
                device_id: [0xAA; 32],
            },
        },
    ];
    let target_dev = [0xBB; 32];

    storage
        .owed_pictures()
        .replace_all_owed(&refs, NOW)
        .expect("save owed");
    storage
        .owed_pictures()
        .stage_host_owed(&target_dev, &refs, NOW)
        .expect("stage host owed");
    storage
        .owed_pictures()
        .activate_host_owed(&target_dev, NOW + 1)
        .expect("activate host owed");

    let key2 = SymmetricKey::generate();
    storage.rekey(key2).expect("rekey");

    assert_eq!(
        storage.owed_pictures().list_owed().expect("list owed"),
        refs
    );
    assert_eq!(
        storage
            .owed_pictures()
            .list_active_host_owed(&target_dev)
            .expect("list host owed"),
        refs
    );
}
