// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A linked device's number is drawn at random, so two devices of one
//! identity that link from registries which do not know each other's new
//! device get different numbers and so different device keys
//! (vauchi/private#1492; owner, 2026-12-03: "Random device number now;
//! only roots link later").

use proptest::prelude::*;
use vauchi_core::Identity;
use vauchi_core::identity::{DeviceInfo, DeviceNumber, DeviceRegistry, LINKED_DEVICE_INDEXES};
use vauchi_core::rng::{DeterministicRng, SecureRng};

/// Draws for two links, one from each of two seeds.
const LINK_PAIRS: u64 = 1_000;

/// Alice's registry as her phone and her tablet both hold it: the two of
/// them, neither yet knowing a device the other links next.
fn phone_and_tablet() -> (Identity, DeviceRegistry) {
    let alice = Identity::create("Alice", 0);
    let mut registry = alice.initial_device_registry();
    let tablet = DeviceInfo::derive(
        alice.master_seed(),
        DeviceNumber::from_u32(1),
        "Tablet".into(),
        0,
    );
    registry
        .add_device_unsigned(tablet.to_registered(alice.master_seed()))
        .unwrap();
    (alice, registry)
}

fn drawn(alice: &Identity, registry: &DeviceRegistry, rng: &dyn SecureRng) -> DeviceNumber {
    registry.draw_linked_device_number(alice.master_seed(), || {
        let mut bytes = [0u8; 4];
        rng.fill_bytes(&mut bytes);
        u32::from_le_bytes(bytes)
    })
}

fn keys(alice: &Identity, number: DeviceNumber) -> ([u8; 32], [u8; 32]) {
    let device = DeviceInfo::derive(alice.master_seed(), number, String::new(), 0);
    (*device.device_id(), *device.exchange_public_key())
}

// @internal
#[test]
fn the_linked_range_holds_neither_the_first_device_nor_a_counted_or_restored_number() {
    assert_eq!(
        (
            LINKED_DEVICE_INDEXES.contains(&0),
            LINKED_DEVICE_INDEXES.contains(&u32::from(u16::MAX)),
            LINKED_DEVICE_INDEXES.end <= 0x8000_0000,
        ),
        (false, false, true)
    );
}

// @internal
#[test]
fn links_from_two_registries_that_do_not_know_each_other_get_different_numbers_and_keys() {
    let (alice, registry) = phone_and_tablet();
    let mut same = Vec::new();
    let mut compared = 0;
    for seed in 0..LINK_PAIRS {
        compared += 1;
        let by_phone = drawn(&alice, &registry, &DeterministicRng::from_seed(seed));
        let by_tablet = drawn(
            &alice,
            &registry,
            &DeterministicRng::from_seed(seed + LINK_PAIRS),
        );
        let (phone_keys, tablet_keys) = (keys(&alice, by_phone), keys(&alice, by_tablet));
        if by_phone == by_tablet || phone_keys.0 == tablet_keys.0 || phone_keys.1 == tablet_keys.1 {
            same.push(seed);
        }
    }
    assert_eq!((compared, same), (LINK_PAIRS, Vec::<u64>::new()));
}

// @internal
#[test]
fn two_links_on_the_operating_systems_randomness_get_different_numbers() {
    let (alice, registry) = phone_and_tablet();
    let draw = || u32::from_le_bytes(vauchi_core::crypto::random_bytes::<4>());
    let first = registry.draw_linked_device_number(alice.master_seed(), draw);
    let second = registry.draw_linked_device_number(alice.master_seed(), draw);
    assert_ne!(first, second);
    assert!(
        LINKED_DEVICE_INDEXES.contains(&first.to_u32())
            && LINKED_DEVICE_INDEXES.contains(&second.to_u32())
    );
}

// @internal
#[test]
fn a_draw_naming_a_listed_device_or_falling_outside_the_range_is_drawn_again() {
    let (alice, mut registry) = phone_and_tablet();
    let listed = LINKED_DEVICE_INDEXES.start + 7;
    let watch = DeviceInfo::derive(
        alice.master_seed(),
        DeviceNumber::from_u32(listed),
        "Watch".into(),
        0,
    );
    registry
        .add_device_unsigned(watch.to_registered(alice.master_seed()))
        .unwrap();
    let kept = LINKED_DEVICE_INDEXES.start + 8;
    let mut draws = [
        0,
        1,
        u32::from(u16::MAX),
        listed,
        0x8000_0000 | listed,
        kept,
    ]
    .into_iter();
    let number = registry.draw_linked_device_number(alice.master_seed(), || draws.next().unwrap());
    assert_eq!((number, draws.next()), (DeviceNumber::from_u32(kept), None));
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // @internal
    #[test]
    fn every_linked_number_is_in_range_and_names_no_listed_device(seed in any::<u64>()) {
        let (alice, registry) = phone_and_tablet();
        let number = drawn(&alice, &registry, &DeterministicRng::from_seed(seed));
        prop_assert!(LINKED_DEVICE_INDEXES.contains(&number.to_u32()));
        prop_assert!(registry.find_device(&keys(&alice, number).0).is_none());
    }
}
