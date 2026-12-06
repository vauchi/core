// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A phone's address book made of plausible people, for measuring the link.
//!
//! Text comes from per-language lists combined at random under a fixed
//! seed, so it varies like real entries without being noise. Keys,
//! ids, signatures and picture hashes come from real key generation or
//! the seeded generator's full 64-bit output, so they stay high-entropy.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasherDefault;

use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::crypto::{SigningKeyPair, SymmetricKey};
use vauchi_core::identity::{
    DeviceInfo, DeviceNumber, DeviceRegistry, PinnedDeviceKeys, RegistryBroadcast,
};
use vauchi_core::limits::{MAX_FIELD_NOTE_CHARS, MAX_PERSONAL_NOTE_CHARS};
use vauchi_core::sync::ContactDeviceRegistrySyncData;
use vauchi_core::sync::FieldStamp;
use vauchi_core::sync::device_sync::ContactActivationSyncData;

use super::cultures::{CULTURES, Culture};

/// About three years of Unix time before 2026-12.
const SINCE: u64 = 1_700_000_000;
const SPAN: u64 = 95_000_000;

/// xorshift64*: seeded, so each contact is the same in every run.
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }

    pub fn percent(&mut self, p: usize) -> bool {
        self.below(100) < p
    }

    pub fn bytes32(&mut self) -> [u8; 32] {
        let mut out = [0; 32];
        for chunk in out.chunks_mut(8) {
            chunk.copy_from_slice(&self.next().to_le_bytes());
        }
        out
    }

    /// One of `patterns`, each `#` a random digit.
    pub fn number(&mut self, patterns: &[&str]) -> String {
        let pattern = *self.pick(patterns);
        self.digits(pattern)
    }

    /// Each `#` becomes a random digit.
    pub fn digits(&mut self, pattern: &str) -> String {
        pattern
            .chars()
            .map(|c| match c {
                '#' => char::from(b'0' + self.below(10) as u8),
                c => c,
            })
            .collect()
    }

    fn at(&mut self) -> u64 {
        SINCE + self.next() % SPAN
    }
}

/// Which notes the owner wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notes {
    /// No personal or field note on any contact.
    None,
    /// Three in ten contacts with a personal note, one in twelve with a
    /// note on one field, of ordinary length.
    Realistic,
    /// As `Realistic`, and the first `n` contacts carry a personal note and
    /// a field note of the longest length the store takes, in real text.
    LongestOnFirst(usize),
}

/// One contact and what the phone holds about it beside its card.
pub struct Person {
    pub contact: Contact,
    pub registry: ContactDeviceRegistrySyncData,
    pub activation: ContactActivationSyncData,
    pub personal_note: Option<String>,
    pub field_note: Option<(String, String)>,
    /// The picture as the snapshot will refer to it: SHA-256 and length.
    pub picture: (String, usize),
    /// The fifth stamped key besides the four every contact has.
    pub fifth_key: String,
}

/// How many devices each contact's own device list holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Devices {
    /// Seven in ten one device, a quarter two, one in twenty three.
    Mixed,
    /// One device for every contact.
    One,
}

pub fn person_with(index: usize, notes: Notes, devices: Devices) -> Person {
    let mut rng = Rng::new(0x5EED_0000 + index as u64);
    let culture = pick_culture(&mut rng);
    let at = rng.at();
    // Ids and the shared key draw from their own stream as well, in place
    // of the system randomness `ContactCard::new`, `ContactField::new` and
    // `SymmetricKey::generate` use.
    let mut id_rng = Rng::new(0x1D5_0000 + index as u64);
    let card = with_seeded_ids(card_of(culture, &mut rng, at), &mut id_rng);
    let field_ids: Vec<String> = card.fields().iter().map(|f| f.id().to_string()).collect();
    let identity = SigningKeyPair::from_seed(&rng.bytes32());
    let mut contact = Contact::from_exchange(
        *identity.public_key().as_bytes(),
        card,
        SymmetricKey::from_bytes(id_rng.bytes32()),
        at,
    );
    let archived = index % 10 == 9;
    if archived {
        contact.archive(at + rng.next() % 1_000_000);
    }
    let id = contact.id().to_string();
    // Notes draw from their own stream, so every mix holds the same people.
    let mut note_rng = Rng::new(!(0x5EED_0000 + index as u64));
    let wants_personal = note_rng.percent(30).then(|| ordinary_length(&mut note_rng));
    let wants_field = note_rng.percent(8).then(|| 20 + note_rng.below(120));
    let field_noted = field_ids[note_rng.below(field_ids.len())].clone();
    let (personal_len, field_len) = match notes {
        Notes::None => (None, None),
        Notes::LongestOnFirst(n) if index < n => (
            Some((MAX_PERSONAL_NOTE_CHARS, true)),
            Some((MAX_FIELD_NOTE_CHARS, true)),
        ),
        _ => (
            wants_personal.map(|chars| (chars, false)),
            wants_field.map(|chars| (chars, false)),
        ),
    };
    let personal_note =
        personal_len.map(|(chars, exact)| text(culture, &mut note_rng, chars, exact));
    let field_note =
        field_len.map(|(chars, exact)| (field_noted, text(culture, &mut note_rng, chars, exact)));
    let fifth_key = match (archived, &personal_note) {
        (true, _) => format!("archive:{id}"),
        (false, Some(_)) => format!("personal_note:{id}"),
        (false, None) => format!("visibility:{id}:{}", field_ids[0]),
    };
    Person {
        registry: contact_registry(&id, &identity, &mut rng, at, devices),
        activation: ContactActivationSyncData {
            contact_id: id,
            push_nonce: None,
            pushed_version: None,
            our_version_acked: Some(1 + rng.below(4) as u64),
            peer_version_held: Some(1 + rng.below(4) as u64),
        },
        contact,
        personal_note,
        field_note,
        picture: (hex::encode(rng.bytes32()), 2_500 + rng.below(5_693)),
        fifth_key,
    }
}

fn pick_culture(rng: &mut Rng) -> &'static Culture {
    let total: usize = CULTURES.iter().map(|c| c.weight).sum();
    let mut roll = rng.below(total);
    for culture in CULTURES {
        if roll < culture.weight {
            return culture;
        }
        roll -= culture.weight;
    }
    &CULTURES[0]
}

/// Most notes are a line; some are a paragraph.
fn ordinary_length(rng: &mut Rng) -> usize {
    match rng.below(10) {
        0..=5 => 20 + rng.below(60),
        6..=8 => 80 + rng.below(170),
        _ => 250 + rng.below(350),
    }
}

/// A name, one or two numbers, usually an e-mail address, often a postal
/// address, sometimes a website and a birthday: 2 to 6 fields.
fn card_of(culture: &Culture, rng: &mut Rng, at: u64) -> ContactCard {
    let (given, given_latin) = *rng.pick(culture.given);
    let (family, family_latin) = *rng.pick(culture.family);
    let name = match culture.family_first {
        true => format!("{family} {given}"),
        false => format!("{given} {family}"),
    };
    let mut fields = vec![(FieldType::Phone, "Mobile", rng.number(culture.phones))];
    if rng.percent(45) {
        let label = *rng.pick(&["Work", "Home", "Office", "Private"]);
        fields.push((FieldType::Phone, label, rng.number(culture.phones)));
    }
    if rng.percent(85) {
        let user = match rng.below(3) {
            0 => format!("{given_latin}.{family_latin}"),
            1 => format!("{}{family_latin}{}", &given_latin[..1], rng.below(100)),
            _ => format!("{given_latin}{}", 1950 + rng.below(56)),
        };
        let email = format!("{user}@{}", *rng.pick(culture.mail));
        fields.push((FieldType::Email, "Email", email));
    }
    if rng.percent(55) {
        let street = *rng.pick(culture.streets);
        let number = (1 + rng.below(180)).to_string();
        let city = *rng.pick(culture.cities);
        let address = culture
            .address
            .replace("{street}", street)
            .replace("{no}", &number)
            .replace("{city}", city);
        fields.push((FieldType::Address, "Home", address));
    }
    if rng.percent(20) {
        let site = format!("https://{family_latin}-{}.{}", rng.below(1000), culture.tld);
        fields.push((FieldType::Website, "Website", site));
    }
    if rng.percent(15) {
        let born = format!(
            "{}-{:02}-{:02}",
            1950 + rng.below(56),
            1 + rng.below(12),
            1 + rng.below(28)
        );
        fields.push((FieldType::Birthday, "Birthday", born));
    }
    let mut card = ContactCard::new(&name);
    for (kind, label, value) in fields {
        let field = ContactField::new(kind, label, &value, at - rng.next() % 10_000_000);
        card.add_field(field).expect("a plausible field validates");
    }
    card
}

/// `card` with its id and its fields' ids drawn from `rng`, in the form the
/// constructors give them (hex of 16 and of 8 random bytes), so the book
/// is the same in every run. The ids are set through the card's serialized
/// form, the only way the public surface offers.
pub fn with_seeded_ids(card: ContactCard, rng: &mut Rng) -> ContactCard {
    let mut json = serde_json::to_value(&card).expect("card JSON");
    json["id"] = hex::encode(&rng.bytes32()[..16]).into();
    for field in json["fields"].as_array_mut().expect("fields") {
        field["id"] = hex::encode(rng.next().to_le_bytes()).into();
    }
    serde_json::from_value(json).expect("the same card under other ids")
}

/// Sentences of 4 to 14 of the language's common words, frequent words
/// drawn more often, with a name or a number now and then, until `chars`
/// characters; `exact` cuts at exactly that many. Sentences from a few
/// templates would repeat within deflate's window and compress far better
/// than people's notes do.
pub fn text(culture: &Culture, rng: &mut Rng, chars: usize, exact: bool) -> String {
    let words: Vec<&str> = culture.words.split(' ').collect();
    let mut out = String::new();
    let mut count = 0;
    while count < chars {
        let length = 4 + rng.below(11);
        let mut sentence = String::new();
        for n in 0..length {
            let word = match rng.below(25) {
                0 => rng.pick(culture.given).0.to_string(),
                1 => (1 + rng.below(500)).to_string(),
                _ => {
                    let u = (rng.next() >> 11) as f64 / (1u64 << 53) as f64;
                    words[(u * u * words.len() as f64) as usize].to_string()
                }
            };
            match n {
                0 => {
                    let mut letters = word.chars();
                    sentence.extend(letters.next().into_iter().flat_map(char::to_uppercase));
                    sentence.extend(letters);
                }
                _ => {
                    sentence.push_str(if rng.percent(7) { "," } else { "" });
                    sentence.push_str(culture.space);
                    sentence.push_str(&word);
                }
            }
        }
        sentence.push_str(culture.stop);
        if !out.is_empty() {
            out.push_str(culture.space);
            count += culture.space.chars().count();
        }
        count += sentence.chars().count();
        out.push_str(&sentence);
    }
    match exact {
        true => out.chars().take(chars).collect(),
        false => out,
    }
}

/// The contact's signed device list as the phone stores it after an
/// exchange: one device for most, two or three for some, each with its
/// own signing key, and the keys pinned.
fn contact_registry(
    id: &str,
    identity: &SigningKeyPair,
    rng: &mut Rng,
    at: u64,
    devices: Devices,
) -> ContactDeviceRegistrySyncData {
    let seed = rng.bytes32();
    let count = match (devices, rng.below(20)) {
        (Devices::One, _) | (Devices::Mixed, 0..=13) => 1,
        (Devices::Mixed, 14..=18) => 2,
        (Devices::Mixed, _) => 3,
    };
    let keys: Vec<SigningKeyPair> = (0..count)
        .map(|_| SigningKeyPair::from_seed(&rng.bytes32()))
        .collect();
    let device = |n: usize| {
        DeviceInfo::derive(
            &seed,
            DeviceNumber::from_u32(n as u32),
            format!("Device {n}"),
            at,
        )
        .to_registered(&seed)
        .with_signing_key(*keys[n].public_key().as_bytes())
    };
    let mut registry = DeviceRegistry::new(device(0), identity);
    for n in 1..count {
        registry.add_device(device(n), identity).expect("room");
    }
    let signer = registry.all_devices()[0].device_id;
    let broadcast = RegistryBroadcast::signed_by_device(&registry, identity, signer, &keys[0], at);
    let pins = PinnedDeviceKeys::from_pairs(
        registry
            .all_devices()
            .iter()
            .map(|d| (d.device_id, d.signing_public_key.expect("named"))),
    );
    ContactDeviceRegistrySyncData {
        contact_id: id.to_string(),
        broadcast_json: broadcast.to_json(),
        pins,
    }
}

/// The owner's own ten devices: the signed list the control response
/// carries, and the ids the stamps name.
pub fn own_devices() -> (DeviceRegistry, Vec<[u8; 32]>) {
    let mut rng = Rng::new(0x0DE7_1CE5);
    let seed = rng.bytes32();
    let identity = SigningKeyPair::from_seed(&rng.bytes32());
    let names = [
        "Pixel 9",
        "iPad Air",
        "MacBook Pro",
        "ThinkPad X1",
        "Galaxy Tab S9",
        "iPhone 15",
        "Work laptop",
        "Kitchen tablet",
        "Fairphone 5",
        "Desktop",
    ];
    let mut devices = names.iter().enumerate().map(|(n, name)| {
        DeviceInfo::derive(
            &seed,
            DeviceNumber::from_u32(n as u32),
            (*name).into(),
            rng.at(),
        )
        .to_registered(&seed)
        .with_signing_key(
            *SigningKeyPair::from_seed(&rng.bytes32())
                .public_key()
                .as_bytes(),
        )
    });
    let mut registry = DeviceRegistry::new(devices.next().expect("ten"), &identity);
    for device in devices {
        registry.add_device(device, &identity).expect("ten fit");
    }
    let ids = registry.all_devices().iter().map(|d| d.device_id).collect();
    (registry, ids)
}

/// The stamp map as `save_field_timestamps` stores it: five stamped keys a
/// contact (contact, card, registry, activation, and archive, note or one
/// field's visibility), `tombstones` removed contacts, and the owner's
/// `device_registry`, a key of no contact. The phone wrote most stamps;
/// the other nine devices the rest; one in twenty name the zero id a
/// legacy map loads with (`storage/stores/sync.rs`), which no device list
/// holds. That share is kept small because a zero id deflates far better
/// than a real one: more of them would shrink the snapshot, and the count
/// is meant as an upper bound. The store's map is a
/// `HashMap`, so its keys leave in hash order; a fixed hasher keeps that
/// order and makes it the same in every run.
pub fn stamp_map(people: &[Person], devices: &[[u8; 32]], tombstones: usize) -> String {
    serde_json::to_string(&stamps(people, devices, tombstones)).expect("string keys")
}

/// The stamp map as `HashMap<String, FieldStamp>`, in its stored order.
pub type Stamps = HashMap<String, FieldStamp, BuildHasherDefault<DefaultHasher>>;

/// The stamps `stamp_map` serializes.
pub fn stamps(people: &[Person], devices: &[[u8; 32]], tombstones: usize) -> Stamps {
    let mut rng = Rng::new(0x57A_3B5);
    let stamp = |rng: &mut Rng| FieldStamp {
        timestamp: rng.at(),
        device_id: match rng.below(100) {
            0..=4 => [0; 32],
            5..=64 => devices[0],
            _ => *rng.pick(devices),
        },
    };
    let mut map = Stamps::default();
    for person in people {
        let id = person.contact.id();
        for kind in [
            "contact",
            "contact_card",
            "contact_registry",
            "contact_activation",
        ] {
            map.insert(format!("{kind}:{id}"), stamp(&mut rng));
        }
        map.insert(person.fifth_key.clone(), stamp(&mut rng));
    }
    for _ in 0..tombstones {
        map.insert(
            format!("contact:{}", hex::encode(rng.bytes32())),
            stamp(&mut rng),
        );
    }
    map.insert("device_registry".to_string(), stamp(&mut rng));
    map
}

/// The notes as the payload's `with_notes` takes them.
pub fn notes_of<'a>(
    people: impl IntoIterator<Item = &'a Person>,
) -> (
    BTreeMap<String, String>,
    BTreeMap<String, BTreeMap<String, String>>,
) {
    let mut personal = BTreeMap::new();
    let mut fields: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for person in people {
        let id = person.contact.id().to_string();
        if let Some(note) = &person.personal_note {
            personal.insert(id.clone(), note.clone());
        }
        if let Some((field, note)) = &person.field_note {
            fields
                .entry(id)
                .or_default()
                .insert(field.clone(), note.clone());
        }
    }
    (personal, fields)
}
