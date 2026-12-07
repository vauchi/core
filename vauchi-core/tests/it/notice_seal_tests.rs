// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The 96-byte notice: its XChaCha20-Poly1305 seal (ADR-019 amendment
//! 2026-11-24) and its three record kinds, against vectors computed
//! independently from the protocol text (vauchi/private#1281, #1388).

use proptest::prelude::*;
use vauchi_core::notice::keys::{Keyed, chain_step, opening_address, refresh_address};
use vauchi_core::notice::record::{Malformed, Record};
use vauchi_core::notice::seal::{NOTICE_BYTES, open, seal};
use zeroize::Zeroizing;

fn vectors() -> serde_json::Value {
    serde_json::from_str(include_str!(
        "../fixtures/test-vectors/notice-core-vectors-v8.json"
    ))
    .expect("notice vectors")
}

fn bytes<const N: usize>(value: &serde_json::Value) -> [u8; N] {
    hex::decode(value.as_str().expect("hex string"))
        .expect("hex")
        .try_into()
        .expect("length")
}

fn keyed(tag: [u8; 16], key: [u8; 32]) -> Keyed {
    Keyed {
        tag,
        key: Zeroizing::new(key),
    }
}

/// The three recorded notices with where each travels and what it says.
fn recorded() -> Vec<(&'static str, Keyed, Record, [u8; NOTICE_BYTES])> {
    let v = vectors();
    let inputs = &v["inputs"];
    let number = u32::try_from(inputs["refresh_number"].as_u64().expect("number")).expect("u32");
    let week = u32::try_from(inputs["week"].as_u64().expect("week")).expect("u32");
    let attempt = u8::try_from(inputs["attempt"].as_u64().expect("attempt")).expect("u8");
    let seed = &v["seed_epoch"];
    vec![
        (
            "update",
            chain_step(&bytes(&seed["notice"])).at,
            Record::UpdateKey {
                update_key: Zeroizing::new(bytes(&inputs["update_key"])),
                commitment: bytes(&inputs["commitment"]),
            },
            bytes(&v["notices"]["update"]),
        ),
        (
            "refresh",
            refresh_address(&bytes(&seed["control"]), week, attempt),
            Record::Refresh {
                refresh_public: bytes(&v["opened"]["r_refresh_public"]),
                number,
                proof_tag: bytes(&v["proof_tag"]),
                send_again: false,
            },
            bytes(&v["notices"]["refresh"]),
        ),
        (
            "opening",
            opening_address(&bytes(&seed["opening"]), number, attempt),
            Record::Opening {
                ephemeral_public: bytes(&v["opened"]["s_ephemeral_public"]),
                number,
                key_id: bytes(&v["opened"]["key_id"]),
                confirmation: bytes(&v["opened"]["conf"]),
            },
            bytes(&v["notices"]["opening"]),
        ),
    ]
}

// @internal
#[test]
fn each_record_kind_has_the_recorded_plaintext() {
    let v = vectors();
    for (kind, _, record, _) in recorded() {
        assert_eq!(
            *record.to_plaintext(),
            bytes::<64>(&v["plaintexts"][kind]),
            "{kind}"
        );
    }
}

// @internal
#[test]
fn each_record_seals_to_the_recorded_notice() {
    for (kind, at, record, notice) in recorded() {
        assert_eq!(seal(&at, &record.to_plaintext()), notice, "{kind}");
    }
}

// @internal
#[test]
fn each_recorded_notice_opens_to_its_record() {
    for (kind, at, record, notice) in recorded() {
        let plaintext = open(&at, &notice).expect(kind);
        assert_eq!(Record::from_plaintext(&plaintext), Ok(record), "{kind}");
    }
}

// @internal
#[test]
fn a_notice_with_any_one_bit_changed_does_not_open() {
    for (kind, at, _, notice) in recorded() {
        for bit in 0..NOTICE_BYTES * 8 {
            let mut altered = notice;
            altered[bit / 8] ^= 1 << (bit % 8);
            assert!(open(&at, &altered).is_none(), "{kind}, bit {bit}");
        }
    }
}

// @internal
#[test]
fn a_notice_does_not_open_under_another_key_or_at_another_tag() {
    let all = recorded();
    for (kind, at, _, notice) in &all {
        let mut other_key = *at.key;
        other_key[0] ^= 1;
        assert!(open(&keyed(at.tag, other_key), notice).is_none(), "{kind}");
        let mut other_tag = at.tag;
        other_tag[15] ^= 1;
        assert!(open(&keyed(other_tag, *at.key), notice).is_none(), "{kind}");
    }
    let (_, update_at, _, _) = &all[0];
    let (_, _, _, refresh_notice) = &all[1];
    assert!(open(update_at, refresh_notice).is_none());
}

// @internal
#[test]
fn a_plaintext_with_an_unknown_kind_or_nonzero_padding_is_malformed() {
    let mut unknown = [0u8; 64];
    // Kinds 0x00..=0x04 are defined (UpdateKey, Refresh, Opening, MessageKey, StreamAck).
    unknown[0] = 0x05;
    assert_eq!(Record::from_plaintext(&unknown), Err(Malformed));
    unknown[0] = 0xff;
    assert_eq!(Record::from_plaintext(&unknown), Err(Malformed));

    for (kind, _, record, _) in recorded() {
        let padding_from = match record {
            Record::UpdateKey { .. } => continue,
            Record::Refresh { .. } => 54,
            Record::Opening { .. } => 61,
            Record::MessageKey { .. } => 64,
            Record::StreamAck { .. } => 13,
        };
        for index in padding_from..64 {
            let mut plaintext = *record.to_plaintext();
            plaintext[index] = 1;
            assert_eq!(
                Record::from_plaintext(&plaintext),
                Err(Malformed),
                "{kind}, byte {index}"
            );
        }
    }
}

/// A refresh's byte 53, the first after its proof tag: bit 0 asks the
/// sender to send the bodies again (owner, 2026-12-05,
/// vauchi/private#1489); any other bit set makes the record malformed, as
/// any nonzero padding does.
// @internal
#[test]
fn a_refresh_s_flags_byte_carries_send_again_in_bit_0_and_nothing_else() {
    let (_, _, record, _) = recorded().swap_remove(1);
    let Record::Refresh {
        refresh_public,
        number,
        proof_tag,
        ..
    } = record
    else {
        panic!("the recorded refresh");
    };
    let flagged = Record::Refresh {
        refresh_public,
        number,
        proof_tag,
        send_again: true,
    };
    let plaintext = *flagged.to_plaintext();
    assert_eq!(plaintext[53], 1);
    assert_eq!(Record::from_plaintext(&plaintext), Ok(flagged));
    for bit in 1..8 {
        for flag in [0u8, 1] {
            let mut altered = plaintext;
            altered[53] = flag | 1 << bit;
            assert_eq!(
                Record::from_plaintext(&altered),
                Err(Malformed),
                "bit {bit}, flag {flag}"
            );
        }
    }
}

proptest! {
    // @internal
    #[test]
    fn a_sealed_plaintext_opens_to_itself_and_seals_the_same_each_time(
        key in any::<[u8; 32]>(),
        tag in any::<[u8; 16]>(),
        plaintext in any::<[u8; 64]>(),
    ) {
        let at = keyed(tag, key);
        let sealed = seal(&at, &plaintext);
        prop_assert_eq!(&sealed[..16], &tag[..]);
        prop_assert_eq!(*open(&at, &sealed).expect("opens"), plaintext);
        prop_assert_eq!(seal(&at, &plaintext), sealed);
    }

    // @internal
    #[test]
    fn a_record_survives_its_plaintext(
        key in any::<[u8; 32]>(),
        commitment in any::<[u8; 31]>(),
        number in any::<u32>(),
        proof_tag in any::<[u8; 16]>(),
        key_id in any::<[u8; 8]>(),
        send_again in any::<bool>(),
    ) {
        let records = [
            Record::UpdateKey { update_key: Zeroizing::new(key), commitment },
            Record::Refresh { refresh_public: key, number, proof_tag, send_again },
            Record::Opening { ephemeral_public: key, number, key_id, confirmation: proof_tag },
        ];
        for record in records {
            let plaintext = record.to_plaintext();
            prop_assert_eq!(Record::from_plaintext(&plaintext), Ok(record));
        }
    }
}
