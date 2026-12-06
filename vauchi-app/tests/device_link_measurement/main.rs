// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Measurement M1 of vauchi/private#1528: how many link parts a realistic
//! address book needs once the snapshot is compressed (plan section 10.1,
//! slice 9m). A part carries 49,000 bytes of deflated snapshot and is
//! posted as 65,536 bytes of base64, every part padded to full size.
//!
//! What is today's real serialization: `DeviceSyncPayload::to_json` over
//! real `Contact`s (cards, keys, visibility rules, archived flag), each
//! contact's signed device list and pins as an exchange stores them
//! (`RegistryBroadcast::signed_by_device`), its activation record, and the
//! owner's personal and field notes as `with_notes` carries them.
//!
//! What stands in for a format not written yet: the whole stamp map is
//! the real `HashMap<String, FieldStamp>` serialized as
//! `save_field_timestamps` stores it, appended to the payload under
//! `field_timestamps` (slice 9c decides its place); each picture is a
//! reference `{target, sha256, len}` under `pictures` (slice 9e). Every
//! contact carries a picture reference, an upper bound. The owner's device
//! list travels in the control response (10.1, (a')), not in the parts:
//! its size is printed beside them.
//!
//! How the people are made: `address_book.rs` draws, under a fixed seed per
//! contact, a culture of eight (Swiss German, French, Italian, Spanish,
//! English, Russian, Japanese, Arabic: three in ten in non-Latin script),
//! a name, one or two phone numbers in that country's format, usually an
//! e-mail address, often a postal address, sometimes a website and a
//! birthday. Seven in ten contacts list one device, a quarter two, one in
//! twenty three. Three in ten have a personal note and one in twelve a
//! note on one field: sentences of about a hundred common words of their
//! language, frequent words more often, a name or number now and then.
//! Sentences from a few templates compressed 12:1, far better than prose;
//! these words deflate as prose does (2026-12-06: 200 notes of 1,000
//! characters 2.67:1 in Latin script, the app's own UI text in five
//! languages 2.64:1). A tenth are archived. Identity keys, device ids and
//! signatures come from real key derivation; shared keys from the system
//! RNG; picture hashes and tombstone ids are 32 random bytes in hex.
//!
//! Three kinds of row. "Today's link" is what the link sends on this
//! commit (`create_full_sync_payload`): every contact, the archived tenth
//! included, and their notes, every contact's device list and activation,
//! the stamp map grouped per contact with the table of the devices it
//! names (private#1528), no picture references. "Planned" is the snapshot as slice 9a will send
//! it, all 2,000 contacts with the archived tenth (plan G24), the stamp map
//! and the picture references, written in today's serialization; the
//! asserted part count is that row's. "Candidate" rows write the planned
//! snapshot in an encoding not built yet (`encodings.rs`).
//!
//! Deflate is `flate2` at its default level, already Core's and the app's
//! dependency. The bounded decompress allocates the declared length once
//! and refuses a stream that yields one byte more.

#![cfg(feature = "content-updates")]

mod address_book;
mod cultures;
mod encodings;
mod peak_alloc;

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use vauchi_core::contact::Contact;
use vauchi_core::contact_card::{ContactCard, ContactField, FieldType};
use vauchi_core::identity::DeviceRegistry;
use vauchi_core::limits::{MAX_FIELD_NOTE_CHARS, MAX_PERSONAL_NOTE_CHARS};
use vauchi_core::sync::DeviceSyncPayload;

use address_book::{Devices, Notes, Person, notes_of, own_devices, person_with, stamp_map, stamps};
use encodings::{Encoding, compact};

#[global_allocator]
static ALLOCATOR: peak_alloc::PeakCounting = peak_alloc::PeakCounting;

/// Deflated snapshot a part carries (plan 10.1, "Transfer: the options").
const PART_BYTES: usize = 49_000;
/// A part as posted: base64 padded to the exchange's 64 KiB.
const PART_POSTED: usize = 65_536;
/// The part count the plan proposed before M1 (owner, OQ12).
const PLANNED_PART_CAP: usize = 32;
/// The part count slice 9a uses: what the owner's 2,000 realistic contacts
/// need, since the count moves and the owner's number stays (M1).
const LINK_PART_CAP: usize = 48;
const CONTACTS: usize = 2_000;
const TOMBSTONES: usize = 500;
/// Above any count that fits `LINK_PART_CAP`, below the store's 10,000.
const UPPER_BOUND: usize = 4_000;

/// A piece of the snapshot whose share is reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Piece {
    Stamps,
    ContactDeviceLists,
    Notes,
    PictureReferences,
}

struct Book {
    people: Vec<Person>,
    contacts: Vec<Contact>,
    own_card: ContactCard,
    device_list: DeviceRegistry,
    device_ids: Vec<[u8; 32]>,
}

impl Book {
    fn new(count: usize, notes: Notes) -> Self {
        Self::with_devices(count, notes, Devices::Mixed)
    }

    fn with_devices(count: usize, notes: Notes, devices: Devices) -> Self {
        let people: Vec<Person> = (0..count).map(|n| person_with(n, notes, devices)).collect();
        let contacts = people.iter().map(|p| p.contact.clone()).collect();
        let (device_list, device_ids) = own_devices();
        Self {
            people,
            contacts,
            own_card: own_card(),
            device_list,
            device_ids,
        }
    }

    /// The first `n` contacts' snapshot as slice 9a will compress it,
    /// without `left_out` when one is named.
    fn snapshot(&self, n: usize, left_out: Option<Piece>) -> String {
        self.encoded(n, left_out, Encoding::Today)
    }

    /// As `snapshot`, with the contact device lists, the stamp map and the
    /// picture references written in `encoding`.
    fn encoded(&self, n: usize, left_out: Option<Piece>, encoding: Encoding) -> String {
        if encoding == Encoding::TodaysLink {
            return self.todays_link(n);
        }
        let people = &self.people[..n];
        let keep = |piece| left_out != Some(piece);
        let today = encoding == Encoding::Today;
        let mut payload = DeviceSyncPayload::new(&self.contacts[..n], &self.own_card, 1)
            .with_contact_activations(people.iter().map(|p| p.activation.clone()).collect());
        if keep(Piece::ContactDeviceLists) && today {
            payload = payload.with_contact_device_registries(
                people.iter().map(|p| p.registry.clone()).collect(),
            );
        }
        if keep(Piece::Notes) {
            payload = payload.with_notes(notes_of(people));
        }
        let mut out = payload.to_json();
        if keep(Piece::ContactDeviceLists) && !today {
            let empty = "\"contact_device_registries\":[]";
            assert!(out.contains(empty), "today's payload names the field");
            let lists = encodings::device_lists(people.iter().map(|p| &p.registry));
            out = out.replacen(empty, &format!("\"contact_device_registries\":{lists}"), 1);
        }
        out.pop();
        if keep(Piece::Stamps) {
            out.push_str(",\"field_timestamps\":");
            out.push_str(&match encoding {
                Encoding::Today => stamp_map(people, &self.device_ids, TOMBSTONES),
                _ => encodings::stamp_map(
                    &stamps(people, &self.device_ids, TOMBSTONES),
                    &self.device_ids,
                    encoding,
                ),
            });
        }
        if keep(Piece::PictureReferences) {
            let pictures = serde_json::Value::Array(
                people
                    .iter()
                    .map(|p| {
                        serde_json::json!({
                            "target": format!("contact:{}", p.contact.id()),
                            "sha256": p.picture.0,
                            "len": p.picture.1,
                        })
                    })
                    .collect(),
            );
            let pictures = if today { pictures } else { compact(pictures) };
            out.push_str(",\"pictures\":");
            out.push_str(&pictures.to_string());
        }
        out.push('}');
        out
    }
}

impl Book {
    /// What today's link sends for the first `n` contacts
    /// (`create_full_sync_payload`): every contact, archived or not
    /// (`carried_contacts`), and their notes, every contact's device list
    /// and activation, the stamp map in Core's own grouped form with its
    /// device table, and no picture references.
    fn todays_link(&self, n: usize) -> String {
        let people = &self.people[..n];
        let contacts: Vec<Contact> = people.iter().map(|p| p.contact.clone()).collect();
        let stamps = stamps(people, &self.device_ids, TOMBSTONES);
        DeviceSyncPayload::new(&contacts, &self.own_card, 1)
            .with_contact_activations(people.iter().map(|p| p.activation.clone()).collect())
            .with_contact_device_registries(people.iter().map(|p| p.registry.clone()).collect())
            .with_notes(notes_of(people))
            .with_conflict_stamps(encodings::conflict_stamps(&stamps))
            .to_json()
    }
}

/// The owner's card: what a person fills in on day one.
fn own_card() -> ContactCard {
    let mut card = ContactCard::new("Alice Wanner");
    for (kind, label, value) in [
        (FieldType::Phone, "Mobile", "+41 79 482 19 07"),
        (FieldType::Email, "Email", "alice.wanner@proton.me"),
        (FieldType::Address, "Home", "Hohlstrasse 112, 8004 Zürich"),
        (FieldType::Website, "Website", "https://alicewanner.ch"),
    ] {
        card.add_field(ContactField::new(kind, label, value, 1_760_000_000))
            .expect("valid");
    }
    address_book::with_seeded_ids(card, &mut address_book::Rng::new(0xA11CE))
}

fn deflate(json: &str) -> Vec<u8> {
    let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(json.as_bytes()).expect("in memory");
    encoder.finish().expect("in memory")
}

/// Allocates `declared` bytes once and refuses a stream that is shorter or
/// yields one byte more (DC-01).
fn bounded_inflate(compressed: &[u8], declared: usize) -> Result<Vec<u8>, String> {
    let mut decoder = DeflateDecoder::new(compressed);
    let mut out = vec![0; declared];
    decoder.read_exact(&mut out).map_err(|e| e.to_string())?;
    let mut probe = [0; 1];
    match decoder.read(&mut probe).map_err(|e| e.to_string())? {
        0 => Ok(out),
        _ => Err(format!(
            "the snapshot expands past its declared {declared} bytes"
        )),
    }
}

struct Measured {
    contacts: usize,
    json: usize,
    deflated: usize,
}

impl Measured {
    fn of(book: &Book, n: usize) -> Self {
        Self::encoded(book, n, Encoding::Today)
    }

    fn encoded(book: &Book, n: usize, encoding: Encoding) -> Self {
        let json = book.encoded(n, None, encoding);
        Self {
            contacts: n,
            json: json.len(),
            deflated: deflate(&json).len(),
        }
    }

    fn parts(&self) -> usize {
        self.deflated.div_ceil(PART_BYTES)
    }

    fn row(&self, shape: &str, peak: Option<usize>) -> String {
        let posted = self.parts() * PART_POSTED;
        format!(
            "{shape} | {} | {} | {} | {:.2} | {} | {} | {} | {posted} | {posted}",
            self.contacts,
            self.json,
            self.deflated,
            self.json as f64 / self.deflated as f64,
            self.parts(),
            self.deflated / self.contacts,
            peak.map_or("-".to_string(), |p| p.to_string()),
        )
    }
}

const HEADER: &str = "shape | contacts | snapshot JSON bytes | deflated bytes | ratio | \
                      parts of 49,000 | deflated bytes a contact | peak bytes of bounded \
                      inflate | up from phone, padded | down to tablet, padded";

/// The asserted row: the planned snapshot of 2,000 realistic contacts in
/// today's serialization, not today's link and not a candidate encoding.
// @internal
#[test]
fn a_realistic_two_thousand_contact_link_fits_its_part_count() {
    let book = Book::new(CONTACTS, Notes::Realistic);
    let json = book.snapshot(CONTACTS, None);
    let compressed = deflate(&json);

    let (inflated, peak) = peak_alloc::peak_of(|| bounded_inflate(&compressed, json.len()));
    let one_short = bounded_inflate(&compressed, json.len() - 1);

    let measured = Measured {
        contacts: CONTACTS,
        json: json.len(),
        deflated: compressed.len(),
    };
    println!("{HEADER}");
    println!(
        "{}",
        measured.row("planned, realistic, today's serialization", Some(peak))
    );
    for piece in [
        Piece::Stamps,
        Piece::ContactDeviceLists,
        Piece::Notes,
        Piece::PictureReferences,
    ] {
        let without = book.snapshot(CONTACTS, Some(piece));
        let deflated_without = deflate(&without).len();
        println!(
            "{piece:?}: {} JSON bytes, {} deflated bytes, {:.1}% of the deflated snapshot",
            json.len() - without.len(),
            compressed.len() - deflated_without,
            100.0 * (compressed.len() - deflated_without) as f64 / compressed.len() as f64,
        );
    }
    println!(
        "the owner's ten-device list, in the control response: {} JSON bytes",
        book.device_list.to_json().len()
    );

    assert!(
        inflated.as_deref() == Ok(json.as_bytes()),
        "the bounded inflate must give back the snapshot"
    );
    assert_eq!(
        one_short.map(|bytes| bytes.len()),
        Err(format!(
            "the snapshot expands past its declared {} bytes",
            json.len() - 1
        )),
        "a declared length one byte short must be refused"
    );
    assert!(
        measured.parts() <= LINK_PART_CAP,
        "the planned snapshot of 2,000 realistic contacts needs {} parts of {PART_BYTES} \
         bytes, more than the {} slice 9a uses: move the cap, not the owner's 2,000",
        measured.parts(),
        LINK_PART_CAP
    );
}

/// Shape (c)'s notes stand at the store's limits, not a character short.
// @internal
#[test]
fn the_longest_notes_stand_at_the_store_limits() {
    let first = 100;
    let short: Vec<(usize, usize, usize)> = (0..first)
        .map(|n| person_with(n, Notes::LongestOnFirst(first), Devices::Mixed))
        .enumerate()
        .map(|(n, person)| {
            let personal = person.personal_note.map_or(0, |note| note.chars().count());
            let field = person
                .field_note
                .map_or(0, |(_, note)| note.chars().count());
            (n, personal, field)
        })
        .filter(|&(_, personal, field)| {
            (personal, field) != (MAX_PERSONAL_NOTE_CHARS, MAX_FIELD_NOTE_CHARS)
        })
        .collect();
    assert_eq!(
        short,
        Vec::new(),
        "(contact, personal note, field note) in characters, where not at the limits"
    );
}

/// Two books built from the same seeds serialize to the same bytes, so a
/// part count cannot move between runs.
// @internal
#[test]
fn the_same_seeds_give_the_same_snapshot() {
    let n = 50;
    let first = Book::new(n, Notes::Realistic).snapshot(n, None);
    let second = Book::new(n, Notes::Realistic).snapshot(n, None);
    let differs_at = first.bytes().zip(second.bytes()).position(|(a, b)| a != b);
    assert!(
        first.len() == second.len() && differs_at.is_none(),
        "the snapshots differ: {} and {} bytes, first difference at {differs_at:?}: {:?}",
        first.len(),
        second.len(),
        differs_at.map(|at| &first[at.saturating_sub(40)..(at + 40).min(first.len())]),
    );
}

/// The same measurement for three more shapes, so the owner sees what
/// moves the count. Run with `--run-ignored only --no-capture`.
// @internal
#[test]
#[ignore = "private#1528: measurement; prints the link compression table"]
fn link_compression_table() {
    println!(
        "the planned snapshot (archived contacts, stamp map, picture references) in \
         today's serialization"
    );
    println!("{HEADER}");
    let shapes = [
        ("(a) no notes", Notes::None),
        ("(b) realistic", Notes::Realistic),
        (
            "(c) 100 with both longest notes",
            Notes::LongestOnFirst(100),
        ),
    ];
    let mut deflated = Vec::new();
    for (shape, notes) in shapes {
        let book = Book::new(CONTACTS, notes);
        println!("{}", row_with_peak(&book, CONTACTS, shape));
        deflated.push(Measured::of(&book, CONTACTS).deflated);
    }
    assert!(
        deflated.is_sorted(),
        "more notes on the same people must not make the snapshot smaller: {deflated:?}"
    );

    let book = Book::new(UPPER_BOUND, Notes::Realistic);
    let mut largests = Vec::new();
    for cap in [PLANNED_PART_CAP, LINK_PART_CAP] {
        let largest = largest_within(&book, cap, Encoding::Today);
        largests.push(largest);
        println!(
            "{}",
            row_with_peak(
                &book,
                largest,
                &format!("(d) largest realistic in {cap} parts")
            )
        );
        println!(
            "{}",
            Measured::of(&book, largest + 1).row("(d) one more", None)
        );
    }
    assert!(
        largests.is_sorted(),
        "a larger part count must hold at least as many contacts: {largests:?}"
    );

    encodings::table(&book);
}

fn row_with_peak(book: &Book, n: usize, shape: &str) -> String {
    let json = book.snapshot(n, None);
    let compressed = deflate(&json);
    let (inflated, peak) = peak_alloc::peak_of(|| bounded_inflate(&compressed, json.len()));
    assert!(inflated.as_deref() == Ok(json.as_bytes()), "{shape}");
    Measured {
        contacts: n,
        json: json.len(),
        deflated: compressed.len(),
    }
    .row(shape, Some(peak))
}

/// Bisects for the most of `book`'s contacts whose snapshot, written in
/// `encoding`, fits `cap`.
fn largest_within(book: &Book, cap: usize, encoding: Encoding) -> usize {
    let fits = |n: usize| Measured::encoded(book, n, encoding).parts() <= cap;
    let (mut good, mut bad) = (1, book.people.len());
    assert!(
        fits(good) && !fits(bad),
        "{bad} contacts were expected not to fit {cap} parts"
    );
    while bad - good > 1 {
        let mid = (good + bad) / 2;
        match fits(mid) {
            true => good = mid,
            false => bad = mid,
        }
    }
    good
}
