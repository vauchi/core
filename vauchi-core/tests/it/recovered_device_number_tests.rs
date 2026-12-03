// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A phone recovered from guardians' hand-backs takes its device number
//! from the half a restored install draws from, as a full-backup restore
//! does: never the first device's 0, a counted number or a linked
//! sibling's number, which would give it that device's keys, and never the
//! lost device's (vauchi/private#1492).

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use proptest::prelude::*;
use vauchi_core::Vauchi;
use vauchi_core::clock::SystemClock;
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, LINKED_DEVICE_INDEXES, RESTORED_DEVICE_INDEXES,
    draw_restored_device_number,
};
use vauchi_core::rng::{DeterministicRng, OsSecureRng, SecureRng};

use crate::common::lost_phone::{alice_pk_hex, hand_over, lost};

/// The lowest number of the half a restored install draws from
/// (`api/vauchi/full_backup.rs`).
const RESTORED_HALF: u32 = 0x8000_0000;

/// The operating system's randomness, except that each 4-byte draw takes
/// the next planned value: the recovery draws its device number 4 bytes at
/// a time.
struct PlannedNumberDraws {
    planned: Mutex<VecDeque<u32>>,
}

impl SecureRng for PlannedNumberDraws {
    fn fill_bytes(&self, buf: &mut [u8]) {
        if buf.len() == 4
            && let Some(value) = self.planned.lock().unwrap().pop_front()
        {
            buf.copy_from_slice(&value.to_le_bytes());
            return;
        }
        OsSecureRng::new().fill_bytes(buf);
    }
}

/// The 32 bits of the number a phone recovering Alice's lost first device
/// takes when its randomness gives `planned` first.
fn recovered_number(planned: &[u32]) -> u32 {
    let lost = lost();
    let rng = Arc::new(PlannedNumberDraws {
        planned: Mutex::new(planned.iter().copied().collect()),
    });
    let mut phone = Vauchi::in_memory_with_clock_and_rng(Arc::new(SystemClock), rng).unwrap();
    let claim = phone.begin_recovery(&alice_pk_hex(&lost)).unwrap();
    for guardian in lost.guardians.iter().take(3) {
        hand_over(guardian.vauchi(), &claim, &phone);
    }
    phone.restore_identity_from_hand_backs(None).unwrap();
    phone
        .identity()
        .unwrap()
        .device_info()
        .device_number()
        .to_u32()
}

// @internal
#[test]
fn a_recovered_phone_never_takes_a_counted_number() {
    let number = recovered_number(&[2]);
    assert!(number >= RESTORED_HALF, "{number:#x}");
}

// @internal
#[test]
fn a_recovered_phone_never_takes_a_number_a_linked_sibling_may_hold() {
    let number = recovered_number(&[(LINKED_DEVICE_INDEXES.start + 5) << 1]);
    assert_eq!(
        (
            LINKED_DEVICE_INDEXES.contains(&number),
            number >= RESTORED_HALF
        ),
        (false, true),
        "{number:#x}"
    );
}

// @internal
#[test]
fn a_draw_naming_the_lost_device_is_drawn_again() {
    let seed = [7u8; 32];
    let lost = RESTORED_HALF | 7;
    let lost_id =
        *DeviceInfo::derive(&seed, DeviceNumber::from_u32(lost), String::new(), 0).device_id();
    let mut draws = [7, RESTORED_HALF | 7, 8].into_iter();
    let number = draw_restored_device_number(&seed, |id| *id == lost_id, || draws.next().unwrap());
    assert_eq!(
        (number, draws.next()),
        (DeviceNumber::from_u32(RESTORED_HALF | 8), None)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    // @internal
    #[test]
    fn every_restored_number_is_in_the_upper_half_and_never_the_lost_one(
        seed in any::<u64>(),
        lost_low in any::<u32>(),
    ) {
        let master_seed = [3u8; 32];
        let lost = lost_low | RESTORED_HALF;
        let lost = DeviceNumber::from_u32(lost);
        let lost_id = *DeviceInfo::derive(&master_seed, lost, String::new(), 0).device_id();
        let rng = DeterministicRng::from_seed(seed);
        let number = draw_restored_device_number(&master_seed, |id| *id == lost_id, || {
            let mut bytes = [0u8; 4];
            rng.fill_bytes(&mut bytes);
            u32::from_le_bytes(bytes)
        });
        prop_assert!(RESTORED_DEVICE_INDEXES.contains(&number.to_u32()));
        prop_assert_ne!(number, lost);
    }
}
