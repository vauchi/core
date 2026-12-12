// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Random owner writes never leave a view the cohort path cannot carry
//! (vauchi/private#1618). Alice's phone and tablet, Bob, and Carol in the
//! group "Close": entries, showing and hiding them, grants to the group,
//! Bob joining and leaving it, pictures, and the tablet's own entries.
//! After every accepted write, three rounds in which every device's tick
//! runs and writes its cover; after every refused one, the writing
//! device's card and groups as they were.

use proptest::prelude::*;

use super::card_size_observed::{Sync, round, settled, turn};
use super::*;
use crate::common::avatars::avatar_of_size;
use crate::common::cohort_relay::cohort_meet;
use crate::common::own_devices::Linked;
use crate::common::relay_installs::Install;
use vauchi_core::api::{VauchiError, VauchiResult};
use vauchi_core::clock::Clock as _;

#[derive(Clone, Debug)]
enum Step {
    /// The phone sets entry `E<slot>`, shown to everyone, to `chars` characters.
    Entry(usize, usize),
    /// The phone shows or hides entry `E<slot>`, when it exists.
    Shown(usize, bool),
    /// The phone grants entry `E<slot>` to "Close", when it exists.
    Grant(usize),
    /// Bob joins or leaves "Close".
    Bob(bool),
    /// The phone sets a picture of this many bytes.
    Picture(usize),
    /// The tablet sets entry `T<slot>`, shown to everyone.
    Tablet(usize, usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0..3_usize, 1..=1_000_usize).prop_map(|(slot, chars)| Step::Entry(slot, chars)),
        (0..3_usize, any::<bool>()).prop_map(|(slot, shown)| Step::Shown(slot, shown)),
        (0..3_usize).prop_map(Step::Grant),
        any::<bool>().prop_map(Step::Bob),
        prop::sample::select(vec![900_usize, 1_024, 2_048, 8_192]).prop_map(Step::Picture),
        (0..2_usize, 1..=1_000_usize).prop_map(|(slot, chars)| Step::Tablet(slot, chars)),
    ]
}

struct World {
    w: Linked,
    carol: Vauchi,
    close: String,
    _carol_install: Install,
}

fn world() -> World {
    let w = settled();
    let carol_install = Install::new();
    let mut carol = carol_install.open(&w.relays);
    carol.create_identity("Carol").unwrap();
    let met = cohort_meet(&w.phone, &carol, w.relays.clock.unix_seconds());
    let close = w.phone.create_group("Close").unwrap().id().to_owned();
    w.phone.add_contact_to_group(&close, &met.b_at_a).unwrap();
    let mut world = World {
        w,
        carol,
        close,
        _carol_install: carol_install,
    };
    rounds(&mut world).unwrap();
    world
}

/// Three rounds: the phone, the tablet, Bob and Carol each tick. Every
/// tick must run and write the fixed slots.
fn rounds(world: &mut World) -> Result<(), TestCaseError> {
    for _ in 0..3 {
        let mut turns: Vec<_> = round(&mut world.w).into_iter().collect();
        turns.push(turn(&world.w.relays, &mut world.carol));
        for (device, (ran, written)) in turns.iter().enumerate() {
            prop_assert!(
                *ran != Sync::Unavailable && *written == [40, 2],
                "device {device}: {ran:?} {written:?}"
            );
        }
    }
    Ok(())
}

fn field_id(device: &Vauchi, label: &str) -> Option<String> {
    let card = device.own_card().unwrap().unwrap();
    card.fields()
        .iter()
        .find(|field| field.label() == label)
        .map(|field| field.id().to_owned())
}

fn set_entry(device: &Vauchi, label: &str, chars: usize) -> VauchiResult<()> {
    let mut card = device.own_card()?.unwrap();
    let value = "x".repeat(chars);
    match field_id(device, label) {
        Some(id) => card.update_field_value(&id, &value, NOW).unwrap(),
        None => {
            let field = ContactField::new(FieldType::Custom, label, &value, NOW);
            card.field_visibility_mut().set_everyone(field.id());
            card.add_field(field).unwrap();
        }
    }
    device.update_own_card(&card).map(drop)
}

fn apply(world: &World, step: &Step) -> VauchiResult<()> {
    let phone = &world.w.phone;
    let bob = &world.w.met.b_at_a;
    match *step {
        Step::Entry(slot, chars) => set_entry(phone, &format!("E{slot}"), chars),
        Step::Shown(slot, shown) => match field_id(phone, &format!("E{slot}")) {
            Some(id) => phone.set_field_shown(&id, shown),
            None => Ok(()),
        },
        Step::Grant(slot) => match field_id(phone, &format!("E{slot}")) {
            Some(id) => phone.set_group_field_visibility(&world.close, &id, true),
            None => Ok(()),
        },
        Step::Bob(join) => {
            let member = phone
                .get_groups_for_contact(bob)?
                .iter()
                .any(|group| group.id() == world.close);
            match (join, member) {
                (true, false) => phone.add_contact_to_group(&world.close, bob),
                (false, true) => phone.remove_contact_from_group(&world.close, bob),
                _ => Ok(()),
            }
        }
        Step::Picture(size) => phone.set_own_avatar(&avatar_of_size(size)),
        Step::Tablet(slot, chars) => set_entry(&world.w.tablet, &format!("T{slot}"), chars),
    }
}

fn writer<'a>(world: &'a World, step: &Step) -> &'a Vauchi {
    match step {
        Step::Tablet(..) => &world.w.tablet,
        _ => &world.w.phone,
    }
}

fn state(device: &Vauchi) -> serde_json::Value {
    serde_json::json!({
        "card": device.own_card().unwrap(),
        "groups": device.list_groups().unwrap(),
    })
}

proptest! {
    // Each case settles four devices and runs up to eighteen rounds: about
    // 12 s a case on a loaded machine, so four keep it well within the
    // 180-second limit.
    #![proptest_config(ProptestConfig::with_cases(4))]

    // @internal
    #[test]
    fn after_every_write_every_tick_runs_or_the_write_changed_nothing(
        steps in prop::collection::vec(step(), 1..7)
    ) {
        let mut world = world();
        for step in &steps {
            let before = state(writer(&world, step));
            match apply(&world, step) {
                Ok(()) => rounds(&mut world)?,
                Err(VauchiError::UpdateTooLarge { max, size, .. }) => {
                    prop_assert!(size > max, "{step:?}: {size} within {max}");
                    prop_assert_eq!(state(writer(&world, step)), before, "{:?}", step);
                }
                Err(other) => prop_assert!(false, "{step:?}: {other:?}"),
            }
        }
    }
}
