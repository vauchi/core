// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

// @internal
#[test]
fn a_bootstrapped_peer_reads_only_visible_fields_from_real_cohort_sync_records() {
    let Meeting {
        mut alice,
        gateway,
        application,
        _directory,
        mut recipient,
        config,
        clock,
        monotonic,
        ..
    } = meeting();
    alice.sync().unwrap();
    let received = recipient.assert_publication(&gateway, 0, NOW, 1, "v@e.co");
    assert_eq!(received.display_name(), "Alice");
    drop(alice);

    let mut alice = Vauchi::new_with(config, clock.clone(), OsSecureRng::shared(), None)
        .unwrap()
        .with_monotonic(monotonic.clone())
        .with_sleeper(Arc::new(FakeSleeper::new()));
    alice.set_ohttp_key_for_testing(OhttpClient::new(gateway.ohttp_key_config()).unwrap());
    alice.sync().unwrap();
    assert_eq!(
        gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        FAST.notices + FAST.contents
    );

    let before = gateway.ohttp_inner_requests().len();
    let mut changed = alice.own_card().unwrap().unwrap();
    let id = changed
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap()
        .id()
        .to_owned();
    changed
        .update_field_value(&id, "next@e.co", NOW + 60)
        .unwrap();
    alice.update_own_card(&changed).unwrap();
    assert_eq!(gateway.ohttp_inner_requests().len(), before);
    clock.advance(Duration::from_secs(60));
    monotonic.advance(Duration::from_secs(60));
    alice.sync().unwrap();
    recipient.assert_publication(&gateway, before, NOW + 60, 2, "next@e.co");
    assert_eq!(application.received().len(), 0);
}

// @internal
#[test]
fn a_group_recipient_receives_the_pseudonym_and_bio_instead_of_profile_defaults() {
    let mut meeting = meeting();
    let mut own = meeting.alice.own_card().unwrap().unwrap();
    own.set_bio("private-default-bio").unwrap();
    meeting.alice.update_own_card(&own).unwrap();
    let contact = meeting.alice.list_contacts().unwrap().pop().unwrap();
    let group = meeting.alice.create_group("Pseudonymous").unwrap();
    meeting
        .alice
        .add_contact_to_group(group.id(), contact.id())
        .unwrap();
    let field = own
        .fields()
        .iter()
        .find(|field| field.value() == "v@e.co")
        .unwrap();
    meeting
        .alice
        .set_group_field_visibility(group.id(), field.id(), true)
        .unwrap();
    meeting
        .alice
        .set_group_display_name_override(group.id(), Some("Alias"))
        .unwrap();
    meeting
        .alice
        .set_group_bio_override(group.id(), Some("public-group-bio"))
        .unwrap();

    meeting.alice.sync().unwrap();
    let received = meeting
        .recipient
        .assert_publication(&meeting.gateway, 0, NOW, 1, "v@e.co");
    assert_eq!(received.display_name(), "Alias");
    assert_eq!(received.bio(), Some("public-group-bio"));
    assert_eq!(meeting.application.received().len(), 0);
}

// @internal
#[test]
fn a_completed_tick_resumes_at_the_next_wall_minute_without_legacy_jitter() {
    let mut meeting = meeting();
    meeting.alice.sync().unwrap();
    let wait = 60 - NOW % 60;
    assert!(matches!(
        meeting.alice.sync().unwrap(),
        vauchi_core::api::VauchiSyncOutcome::TooSoon { retry_after_secs } if retry_after_secs == wait
    ));
    meeting.clock.advance(Duration::from_secs(wait));
    meeting.monotonic.advance(Duration::from_secs(wait));
    meeting.alice.sync().unwrap();
    assert_eq!(
        meeting
            .gateway
            .ohttp_actions()
            .iter()
            .filter(|action| action.as_str() == "cohort_write")
            .count(),
        2 * (FAST.notices + FAST.contents)
    );
    assert_eq!(meeting.application.received().len(), 0);
}
