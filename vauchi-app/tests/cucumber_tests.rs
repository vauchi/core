// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Executable Gherkin tests (PI-16).
//!
//! Runs `.feature` files from the sibling `features/` repo against
//! vauchi-core's API via cucumber-rs. Scenarios whose steps are all bound
//! execute and must pass; scenarios with any unbound step are skipped
//! (features are authored ahead of their step definitions). A genuine step
//! failure, parsing error, or hook error fails the process — this is a real
//! regression gate for the wired scenarios, not a green-no-matter-what
//! scaffold — and the skipped count is surfaced (see `main`).
//!
//! Usage (needs `testing` for the two-party exchange seams; `test-kdf` for
//! fast per-scenario identity creation):
//!   cargo test -p vauchi-app --test cucumber_tests --features testing,test-kdf

use cucumber::{World, tag::Ext as _, writer::Stats as _};
use vauchi_core::{ContactCard, Vauchi};

mod cucumber_cli;
#[path = "it/common/presentation_flow.rs"]
mod presentation_flow;
mod steps;

/// Shared world state for all cucumber scenarios.
///
/// Each scenario gets a fresh VauchiWorld with identity already created.
#[derive(World)]
#[world(init = Self::new)]
pub struct VauchiWorld {
    pub vauchi: Vauchi,
    pub current_card: Option<ContactCard>,
    pub group_before_rename: Option<vauchi_core::contact::Group>,
    pub ble_payload: Option<vauchi_core_testkit::scenarios::ble_payload::BlePayloadScenario>,
    pub pending_field_type: Option<String>,
    pub pending_label: Option<String>,
    pub pending_value: Option<String>,
    pub pending_display_name: Option<String>,
    pub pending_password: Option<String>,
    pub backup_data: Option<Vec<u8>>,
    pub last_result: Result<(), String>,
    pub last_error_message: Option<String>,
    /// Reusable core vocabulary: named test contacts → contact id.
    pub contacts: std::collections::BTreeMap<String, String>,
    /// Reusable core vocabulary: named visibility groups → label id.
    pub groups: std::collections::BTreeMap<String, String>,
    /// Multi-party vocabulary: named parties (Alice, Bob, …), each a full
    /// Vauchi instance, so two of them can drive a real exchange.
    pub parties: std::collections::BTreeMap<String, Vauchi>,
    /// Per-party own-card snapshots taken before an edit, so a later sync step
    /// can compute the delta (party name → pre-edit card).
    pub old_cards: std::collections::BTreeMap<String, ContactCard>,
    /// In-flight exchange sessions keyed by party name — created when a party
    /// initiates a QR exchange and consumed when the exchange completes.
    pub sessions: std::collections::BTreeMap<String, vauchi_core::exchange::ExchangeSession>,
    /// Humble-UI driver: the AppEngine hosting `self.vauchi` after
    /// `I open the app` (ADR-021 — flows are ScreenModel-testable in core).
    pub engine: Option<vauchi_app::ui::AppEngine>,
    /// The networks list social entries are checked against: the bundled
    /// copy until a step loads another.
    pub social_networks: vauchi_core::social::SocialNetworkRegistry,
    /// The OS language tag a shell would push at boot, once a step sets one.
    pub system_locale: Option<String>,
    /// The device whose data a shred scenario destroys, once a step needs it.
    pub shred: Option<vauchi_core_testkit::scenarios::emergency_shred::ShredDevice>,
    /// A second install whose keys the widget shred destroys.
    pub widget_shred: Option<vauchi_core_testkit::scenarios::emergency_shred::ShredDevice>,
    /// Guardians holding shares of a backup key, and the backup itself.
    pub guardian_backup:
        Option<Box<vauchi_core_testkit::scenarios::guardian_backup::GuardianBackup>>,
    /// The guardians who answered a recovery request.
    pub guardians_who_returned: Vec<String>,
    /// A full backup round trip made with Offline mode on.
    pub offline_backup: Option<Box<vauchi_core_testkit::scenarios::offline_backup::OfflineBackup>>,
    /// A fresh install a backup restore was tried on.
    pub restore_target: Option<Box<vauchi_core::Vauchi>>,
    pub weak_password: Option<vauchi_core_testkit::scenarios::full_backup::WeakPassword>,
    pub atomic_import: Option<Box<vauchi_core_testkit::scenarios::full_backup::AtomicImport>>,
    pub restored_install:
        Option<Box<vauchi_core_testkit::scenarios::restored_install::RestoredInstall>>,
    pub backup_engine: Option<Box<vauchi_app::ui::BackupRecoveryEngine>>,
    /// A password backup restored on a fresh install.
    pub identity_restore:
        Option<Box<vauchi_core_testkit::scenarios::identity_restore::IdentityRestore>>,
    /// A card kept on disk by a real `Vauchi`.
    pub stored_card: Option<Box<vauchi_core_testkit::scenarios::stored_card::StoredCard>>,
    /// Alice and Bob about to run their key exchange.
    pub introduction: Option<vauchi_core_testkit::scenarios::secure_channel::Introduction>,
    /// Alice and Bob after their key exchange.
    pub secure_channel: Option<Box<vauchi_core_testkit::scenarios::secure_channel::SecureChannel>>,
    /// The audit log of a device.
    pub security_log: Option<Box<vauchi_core_testkit::scenarios::security_log::SecurityLog>>,
    /// Bob's fingerprint as Alice and Bob's device show it.
    pub contact_fingerprint:
        Option<Box<vauchi_core_testkit::scenarios::contact_fingerprint::ContactFingerprint>>,
    /// What a duress scenario carries between steps beyond the profile itself.
    pub duress: Box<vauchi_core_testkit::scenarios::duress_mode::DuressNotes>,
    /// The file the scenario's own profile lives in, so a step can read it as
    /// someone holding the device would.
    pub profile_file: Box<vauchi_core_testkit::scenarios::duress_mode::at_rest::OnDisk>,
    /// Contacts' own devices, a second own device and the groups and entries
    /// the last Visibility Labels step named.
    pub label_notes: Box<vauchi_core_testkit::scenarios::visibility_labels::Notes>,
    /// What the app answered the last form save with.
    pub last_action: Option<vauchi_app::ui::ActionResult>,
    /// Bob's field, the platform and what tapping or pressing it gave.
    pub contact_actions: Box<vauchi_core_testkit::scenarios::contact_actions::Notes>,
    /// The link Core gives the own card's social entry.
    pub profile_link: Option<String>,
    /// The clock the demo contact's tips fall due on.
    pub demo_clock: Option<std::sync::Arc<vauchi_core::clock::FakeClock>>,
    /// The profile directory of the app pointed at a relay it cannot verify,
    /// and what that relay read, until a step takes it.
    pub unverified_relay: Option<(tempfile::TempDir, Option<std::thread::JoinHandle<Vec<u8>>>)>,
}

impl std::fmt::Debug for VauchiWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VauchiWorld")
            .field("current_card", &self.current_card)
            .field("pending_field_type", &self.pending_field_type)
            .field("pending_label", &self.pending_label)
            .field("pending_value", &self.pending_value)
            .field("last_result", &self.last_result)
            .field("last_error_message", &self.last_error_message)
            .finish()
    }
}

impl VauchiWorld {
    fn new() -> Self {
        let profile_file =
            Box::new(vauchi_core_testkit::scenarios::duress_mode::at_rest::OnDisk::fresh());
        let mut vauchi = profile_file.open();
        vauchi.create_identity("TestUser").unwrap();
        VauchiWorld {
            vauchi,
            current_card: None,
            group_before_rename: None,
            ble_payload: None,
            pending_field_type: None,
            pending_label: None,
            pending_value: None,
            pending_display_name: None,
            pending_password: None,
            backup_data: None,
            last_result: Ok(()),
            last_error_message: None,
            contacts: std::collections::BTreeMap::new(),
            groups: std::collections::BTreeMap::new(),
            parties: std::collections::BTreeMap::new(),
            old_cards: std::collections::BTreeMap::new(),
            sessions: std::collections::BTreeMap::new(),
            engine: None,
            social_networks: vauchi_core::social::SocialNetworkRegistry::with_defaults(),
            system_locale: None,
            shred: None,
            widget_shred: None,
            guardian_backup: None,
            guardians_who_returned: Vec::new(),
            offline_backup: None,
            restore_target: None,
            weak_password: None,
            atomic_import: None,
            restored_install: None,
            backup_engine: None,
            identity_restore: None,
            stored_card: None,
            introduction: None,
            secure_channel: None,
            security_log: None,
            contact_fingerprint: None,
            duress: Box::default(),
            profile_file,
            label_notes: Box::default(),
            last_action: None,
            contact_actions: Box::default(),
            profile_link: None,
            demo_clock: None,
            unverified_relay: None,
        }
    }

    /// A named multi-party Vauchi instance (created via `a user "…"`).
    pub fn party(&self, name: &str) -> &Vauchi {
        self.parties
            .get(name)
            .unwrap_or_else(|| panic!("no party named {name:?}"))
    }

    /// Mints a synthetic *exchanged* contact (so `is_exchanged()` holds, as
    /// visibility overrides require) and registers it by name. The public key
    /// is a deterministic distinct filler — visibility tests never do crypto
    /// with it, only address the contact by its derived id.
    pub fn add_test_contact(&mut self, name: &str) -> String {
        use vauchi_core::{Contact, SymmetricKey};
        let mut public_key = [0u8; 32];
        public_key[0] = (self.contacts.len() as u8).wrapping_add(1);
        for (i, b) in name.bytes().enumerate().take(31) {
            public_key[i + 1] = b;
        }
        let card = ContactCard::new(name);
        let contact = Contact::from_exchange(public_key, card, SymmetricKey::generate(), 0);
        let id = contact.id().to_string();
        self.vauchi.add_contact(contact).unwrap();
        self.contacts.insert(name.to_string(), id.clone());
        id
    }

    pub fn contact_id(&self, name: &str) -> String {
        self.contacts
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no test contact named {name:?}"))
    }

    pub fn group_id(&self, name: &str) -> String {
        self.groups
            .get(name)
            .cloned()
            .unwrap_or_else(|| panic!("no visibility group named {name:?}"))
    }

    /// Resolves an own-card field label to its generated id.
    pub fn own_field_id(&self, label: &str) -> String {
        self.vauchi
            .own_card()
            .unwrap()
            .unwrap()
            .fields()
            .iter()
            .find(|f| f.label() == label)
            .unwrap_or_else(|| panic!("no own-card field labeled {label:?}"))
            .id()
            .to_string()
    }
}

/// What the runner thread gets. The main thread's 8 MiB was too little once
/// the notice core's steps were compiled in by default: the runner's future
/// holds every step binding (vauchi/private#1608).
const RUNNER_STACK_BYTES: usize = 256 * 1024 * 1024;

fn main() {
    let runner = std::thread::Builder::new()
        .name("cucumber-runner".into())
        .stack_size(RUNNER_STACK_BYTES)
        .spawn(run_the_features)
        .expect("the cucumber runner thread starts");
    if let Err(panic) = runner.join() {
        std::panic::resume_unwind(panic);
    }
}

fn run_the_features() {
    // Three gates below: a genuine step failure fails the process, a coverage
    // FLOOR fails if a previously-wired scenario silently regresses to skipped
    // (a lost step binding), and a scenario listed in NOT_YET_PASSING must
    // still fail. Unbound scenarios are otherwise tolerated and
    // reported. Still deferred: `@wip`-tagging the aspirational features so the
    // exclusion is explicit rather than implicit. See
    // `problems/2026-07-04-cucumber-backgrounds-fail-silently`.
    let features_dir = format!(
        "{}/../../features",
        std::env::var("CARGO_MANIFEST_DIR")
            .expect("CARGO_MANIFEST_DIR is set by cargo test and cargo nextest")
    );

    // CI clones the sibling features/ repo before this job; locally it may be
    // absent until `just setup`. Skip gracefully instead of failing.
    if !std::path::Path::new(&features_dir).exists() {
        eprintln!(
            "Skipping cucumber tests: features directory not found at {features_dir}. \
             Run `just setup` to clone the features repo."
        );
        return;
    }

    // A filter given to `filter_run` is ignored once the command line names
    // tags, so the tag filter is taken off the options and applied here.
    let cli = match cucumber_cli::parse_from(
        // nosemgrep: rust.lang.security.args.args — cucumber integration test runner CLI flags
        std::env::args()
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str),
    ) {
        Ok(cucumber_cli::Invocation::Run(cli)) => *cli,
        Ok(cucumber_cli::Invocation::TestNameFilter(name)) => {
            println!("cucumber: no scenario is named by a test name, nothing runs for {name:?}");
            return;
        }
        Err(exit) => {
            if exit.code == 0 {
                print!("{}", exit.message);
            } else {
                eprint!("{}", exit.message);
            }
            std::process::exit(exit.code);
        }
    };
    let mut wired = cli.clone();
    let tags = wired.tags_filter.take();
    let writer = futures::executor::block_on(VauchiWorld::cucumber().with_cli(wired).filter_run(
        features_dir.clone(),
        move |feature, rule, scenario| {
            !not_yet_passing(scenario)
                && tags.as_ref().is_none_or(|tags| {
                    tags.eval(
                        feature
                            .tags
                            .iter()
                            .chain(rule.iter().flat_map(|rule| &rule.tags))
                            .chain(scenario.tags.iter()),
                    )
                })
        },
    ));

    let scenarios = writer.scenarios_stats();
    let executed = scenarios.passed + scenarios.failed;
    eprintln!(
        "cucumber coverage: {executed}/{} scenarios executed \
         ({} passed, {} skipped [unbound steps], {} failed)",
        scenarios.total(),
        scenarios.passed,
        scenarios.skipped,
        scenarios.failed,
    );

    // The listed scenarios run before any gate decides, so a run that fails
    // elsewhere still says whether they fail as listed.
    for (name, gate) in NOT_YET_PASSING {
        eprintln!("cucumber: not yet passing, runs next and must fail: {name:?} ({gate})");
    }
    let mut gated = cli;
    gated.tags_filter = None;
    gated.re_filter = None;
    let held = futures::executor::block_on(
        VauchiWorld::cucumber()
            .with_cli(gated)
            .filter_run(features_dir, |_, _, scenario| not_yet_passing(scenario)),
    );
    let held = held.scenarios_stats();
    let mut gate_failed = false;

    // Skipped (unbound) scenarios are tolerated by design; a genuine failure is
    // a regression in a wired scenario and must fail CI.
    if writer.execution_has_failed() {
        eprintln!(
            "cucumber GATE failed: {} step failure(s), {} parsing error(s), \
             {} hook error(s) in a wired scenario.",
            writer.failed_steps(),
            writer.parsing_errors(),
            writer.hook_errors(),
        );
        gate_failed = true;
    }

    // Coverage floor: a currently-wired scenario (all steps bound) must not
    // silently drop to skipped — e.g. a renamed or removed step definition. A
    // FLOOR, not an exact count, so the features repo authoring more scenarios
    // only grows `passed` and never flakes this; it trips only when a wired
    // scenario loses its binding. Bump this when you wire more step
    // definitions; if CI reports a drop, a wired scenario lost its binding —
    // investigate the binding, don't just lower the floor.
    // 133 since 2026-10-20: features deleted the two WhatNext reading
    // scenarios, whose options left the app 2026-05-21 (private#631).
    // 129 since 2026-10-29: the pre-signed messages are retired (#911), and
    // with them the steps of their generation, inspection and storage
    // scenarios; features !176 rewrote the spec to the purge signed at send
    // time, whose steps wire 129.
    // 122 since 2026-11-11: the planned scenarios left the public features
    // repo for a private record (vauchi/private#1229). Seven of them bound
    // only to no-op steps (`perf_noop_memory` and its kin: action menu,
    // clipboard toast, language override, regional phone format, RTL for
    // Arabic and Hebrew, small-list memory), so they passed without checking
    // anything; the floor drops by exactly those seven. Their Then steps,
    // bound by no other scenario, are deleted, so they stop binding before
    // features removes them (its lint:wired-scenarios refuses to drop a
    // scenario core still runs).
    // 121 since 2026-11-11: the Portuguese row of "Core languages are
    // supported" passed on a no-op, though no Portuguese copy ships; its
    // step is gone and the row no longer binds (vauchi/private#1237).
    // Four remaining no-op scenarios leave the run (#1237): Argon2 costs
    // are checked by a production-parameter vector test; unmeasured list,
    // search and query performance promises move to the private backlog.
    // 121 since 2026-11-30: five BLE payload scenarios share test-kit phases (#1448).
    // 127 after the card, group and appearance step corrections (#1448).
    // 140 since 2026-11-30: the 13 Emergency Shred scenarios run on a real device
    // directory and keychain (#1448).
    // 145 since 2026-11-30: the five Guardian Key Shard Backup Recovery scenarios
    // run on real guardians and a real Offline-mode round trip (#1448).
    // 153 since 2026-11-30: twelve of the fourteen Backup Format Versioning scenarios
    // assert on real backup bytes, restores and installs; the Argon2id parameter
    // scenario cannot run under test-kdf, and the password-backup scenario names
    // format 0x06 where Core writes 0x07 (#1448).
    // 181 since 2026-12-02: the count the wired run passes on features main
    // after the Panic Button, backup, Security and duress bindings (#1448).
    // 178 since 2026-12-04: three Backup Format Versioning scenarios name the
    // backup versions vauchi/private#1500 replaced; they run in
    // NOT_YET_PASSING, which fails if one stops failing or loses its binding,
    // and return here with the features MR.
    // Still 178 once their steps take the reworded text: on the old features
    // text the three bind to nothing and are skipped, so the floor rises
    // only after the features MR has merged.
    // 180 since the reworded Backup Format Versioning is on features main:
    // two of the three pass again, and the version 3 scenario is gone with
    // the API it described (vauchi/private#1500).
    // 201 since 2026-12-11: 19 Visibility Labels scenarios run on the test-kit
    // and app flows their integration tests share; the passing count on features
    // main was 182 before them (#1448).
    // 207 since 2026-12-11: six Visibility Control scenarios run on the same
    // test-kit phases (#1448).
    // 224 since 2026-12-11: seventeen Contacts Management scenarios join them
    // (#1448).
    // 240 since 2026-12-11: sixteen Contact Actions scenarios run on the
    // test-kit phases and the contact screen flow their tests share (#1448).
    // 245 since 2026-12-11: five Contact Card Management scenarios on the
    // own card join them: the empty name, the picture and the profile link
    // (#1448).
    const MIN_WIRED_SCENARIOS: usize = 245;
    if scenarios.passed < MIN_WIRED_SCENARIOS {
        eprintln!(
            "cucumber GATE failed: {} wired scenario(s) passed, expected at least \
             {MIN_WIRED_SCENARIOS} — a previously-wired scenario regressed to \
             skipped (lost its step binding).",
            scenarios.passed,
        );
        gate_failed = true;
    }

    if held.passed > 0 || held.failed != NOT_YET_PASSING.len() {
        eprintln!(
            "cucumber GATE failed: of {} scenario(s) listed as not yet passing, {} passed \
             and {} failed. A listed scenario that passes, or that the features no \
             longer hold, leaves NOT_YET_PASSING with its gate.",
            NOT_YET_PASSING.len(),
            held.passed,
            held.failed,
        );
        gate_failed = true;
    }
    if gate_failed {
        std::process::exit(1);
    }
}

/// Wired scenarios this branch's Core does not pass yet, each with the gate
/// that tracks it. They run apart from the rest and must fail, so the entry
/// goes as soon as one passes; the steps stay bound and compiled.
const NOT_YET_PASSING: &[(&str, &str)] = &[(
    "Restored contacts continue exchanging updates",
    "vauchi/private#1375 restored-device bootstrap",
)];

fn not_yet_passing(scenario: &cucumber::gherkin::Scenario) -> bool {
    NOT_YET_PASSING
        .iter()
        .any(|(name, _)| scenario.name == *name)
}
