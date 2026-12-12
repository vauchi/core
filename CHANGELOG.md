<!-- SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Changelog

All notable changes to vauchi-core are documented here.
Format follows [Keep a Changelog](https://keepachangelog.com/).

## [Unreleased]

### Added

- Embedded languages (vauchi/private#1246): Core ships German, French,
  Spanish and Italian beside English, so a phone opens in its language
  with no shell file or content-update cycle. The avatar's edit action
  speaks the screen's language too (vauchi/private#1237).
- Pinned actions (vauchi/private#1304): a screen can keep a decision in
  view. Core sends up to three actions in the bar's `pinned` group to a
  shell that reports `pinned_actions`, and leaves them in the content for
  one that does not. The reconnect question uses it, and asks in one line
  over the code whether the other person is there. The contract moves to
  v0.99.0, which carries the group and the report.
- The native status item (vauchi/private#1029): Core shows a status item
  to a shell that has a system tray, and `vauchi_core` re-exports
  `StatusItemSpec`. The contract moves to v0.98.0, which carries the
  native status item and its availability.
- The duress lock policy (ADR-032 amendment 2026-11-10,
  vauchi/private#1117): `setup_duress_pin_with_biometric_unlock` sets a
  6-digit duress PIN behind biometric unlock;
  `setup_duress_password_with_app_password` sets duress up with two real
  passwords under the backup password rule; `duress_unlock()` names the
  branch; `Vauchi::authenticate_at_lock` refuses a PIN typed before the
  biometric pass as a wrong one. `VauchiError::WeakCredential` names the
  credential that fell short. A full backup keeps the branch.

### Deprecated

- `setup_duress_password`, the old name of
  `setup_duress_pin_with_biometric_unlock`. Consumers that deny warnings
  stop compiling until they move to the new name.

### Changed

- Core 0.106.0 also carries contract v0.98.0 (vauchi/private#1029).
  Its native status item changes the Command/Event surface. Consumers
  must move their display and hardware pins to the same contract version
  to avoid compiling against two incompatible copies of the crate.
- The authenticated multi-stage exchange API requires Core 0.106.0
  (vauchi/private#1217). `StageQr` carries a reveal-only frame and keyed
  terminal frames; `format_both_qr` requires the reveal key and DONE tag.
  The legacy IN3D codec and preassembled reassembly-buffer constructor are
  removed. Peers must both use the authenticated wire protocol.
- Exchange selection offers Hover, Glance and Link. The other modes are
  deferred; saved preferences and capability fallback follow this scope.
- Core 0.104.0 was selected because 0.103.0's public
  `vauchi_core::sync::MerkleTree` and `DeltaError::CompressionError` are
  gone (vauchi/private#880). No consumer used them.
- Core 0.103.0 was selected because the migration/reset/shred
  safety changes intentionally break Rust source compatibility
  (vauchi/private#1178). `ShredReport` literals must supply
  `key_files_complete`; callers must include that result when deciding
  whether key-file cleanup completed. A successful file count alone does
  not establish complete cleanup.
- Database paths authorize cleanup of that database and its companions.
  Callers that own an exclusive profile directory must explicitly declare
  it with `VauchiConfig::with_profile_directory` before requesting directory
  cleanup. Directory ownership is checked against the actual database path.
- The exchange constructors that take a card are public only with the
  `testing` feature, or in a build without `network-rustls`
  (vauchi/private#1602): `ExchangeSession::new_qr`, `resume_qr`,
  `new_usb` and `new_nfc`, `BleCardPayload::new`,
  `MultiStageSession::for_identity`, `serialize_link_card_payload` and
  `serialize_link_card_payload_with_registry`. A shell starts each
  exchange from the groups picked, through `Vauchi::qr_exchange_session`,
  `usb_exchange_session`, `ble_card_payload`,
  `multi_stage_exchange_session` and `start_link_exchange_for`, so it
  cannot send a field the owner did not pick. A consumer calling one of
  the constructors without `testing` stops compiling.
- `Vauchi::multi_stage_exchange_session`, `start_link_exchange_for` and
  `accept_link_exchange_payload_for` take the name the owner picked for
  the exchange (`Option<&str>`) after the group ids; the card, and a
  Link's claimed name, carry it (vauchi/private#1606). A consumer calling
  them with the group ids alone stops compiling.

### Removed

- `Vauchi::accept_link_exchange(link)`, which since 0.101.0 always
  refused a link opened without its code. Every consumer now calls
  `accept_link_exchange_with_code` (vauchi/private#727). A consumer still
  calling the one-argument form stops compiling.
- The crypto paths named for what the files did not hold
  (vauchi/private#1359), with no alias left behind:
  `crypto::kdf` is now `crypto::hkdf`, `crypto::x3dh` is now
  `crypto::x25519`, and `X3DHKeyPair`, a plain X25519 key pair, is now
  `X25519KeyPair` at every path it was exported from (`vauchi_core`,
  `crypto`, `exchange`, `exchange::x3dh`). The OS random source moved
  from the crypto module's root to `crypto::random`, still re-exported
  as `crypto::random_bytes` and `crypto::random_fill`. A consumer using
  an old path stops compiling; the next release is a breaking one.
- Names that called the two-DH key agreement X3DH
  (vauchi/private#1525), with no alias left behind: `exchange::x3dh` is
  now `exchange::key_agreement`, `X3DH` is now `TwoDhKeyAgreement` at
  every path it was exported from (`vauchi_core`, `exchange`),
  `Identity::x3dh_keypair` is now `exchange_keypair`,
  `LinkCardPayload::x3dh_pubkey` is now `exchange_pubkey`,
  `ExchangeSession::new_qr_with_x3dh` (vauchi-core, `testing` feature)
  is now `new_qr_with_exchange_keypair`, and the vauchi-core-testkit
  crate's `Introduction::x3dh_completes` is now
  `key_agreement_completes`. Derivation
  labels and wire names are unchanged. A consumer using an old name
  stops compiling.

### Security

- Multi-stage payloads prove ownership of the claimed identity, and
  confirmation and peer-save frames bind the authenticated transcript.
  Contact, recovery and ratchet writes commit together. Hover starts
  proximity capture on discovery through the presentation route and
  validates recorded audio before resampling (vauchi/private#1217).
- `Vauchi::new` refuses a plaintext relay or OHTTP relay URL from
  `VauchiConfig`, as `set_relay` already did: https, `wss`, or plain
  http or `ws` to a loopback host only (ADR-037 addendum,
  vauchi/private#1066). A stored plaintext relay URL is no longer used
  at launch; the built-in relay stays in place. A consumer passing
  `http://` or `ws://` to a non-loopback relay now gets an error.
- Every exchange mode sends the own card cut to the groups the owner
  picked for that exchange, by the rule card updates follow, and a field
  set to Nobody stays out even when a group lists it
  (vauchi/private#1602, #1604). Deleting the last group leaves a Nobody
  field hidden. A Link files the new contact in the groups picked,
  records the card it sent so a later revocation reaches the peer, and
  signs the card the owner's choice allows when it is signed.

## [0.99.0] — 2026-11-04

The minor moves because Core takes contract v0.97.0, whose new fields
Rust consumers that build these types with literals must name, and because
migration v108 changes the kept-offer storage.

### Added

- Core sends the copy a display shell looked up itself (ADR-066,
  vauchi/private#1029): every presentation profile carries the window
  title, a searchable list its search placeholder, and a QR capture its
  field placeholder and submit label (contract v0.97.0).
- The guardian delivery carries the guardian's token, and an in-person
  vouch attaches it (vauchi/private#796).
- After a social recovery, a rekey that is provably the recovered
  contact's is accepted as it arrives; resends stop after 14 days. The new
  phone completes a rekey with a contact's answer, and each sync sends the
  offers and answers that are due (vauchi/private#796).
- A recovered contact met again in person is folded into, not duplicated;
  a contact met in person gets a continuation signed with the old key
  (vauchi/private#796).
- The new phone and its recovery screen list the contacts still waiting
  for their rekey and those that did not answer (vauchi/private#796).
- A rekey or continuation taken on one of a contact's devices reaches its
  siblings; a rekey settled on one of the recovered owner's devices reaches
  the others with the contact's shared key; a device linked while contacts
  wait takes over the waiting list, offers, proof and old seed
  (vauchi/private#796).

### Changed

- Core is on contract v0.97.0 (vauchi/private#1029).
- A rekey moves a contact only with a `RecoveryAuthorization`, which one
  check makes; a waiting contact records that it was met again
  (vauchi/private#796).
- The locale catalogue is re-vendored at locales `432ce85`.

### Fixed

- Migrations v105 and v106 stay as Core 0.98.0 shipped them; v108 adds
  `kept_at` and drops the kept-offer table (vauchi/private#796).
- A rekey ends the old identity's device registry and handshake, and the
  new phone holds the handshake back from a contact until its rekey
  completes (vauchi/private#796).
- The device-link full sync leaves the old identity's seed on the device
  that restored it (vauchi/private#796).
- A rekey is accepted only on vouchers from the contact's own contacts,
  never on guardian tokens the old key signed, and no rekey offer is
  accepted until the policy guardians' certificate exists
  (vauchi/private#796).
- A continuation signed with the old key merges no contacts, and the
  restored phone sends none (vauchi/private#796).

## [0.98.0] — 2026-11-03

### Added

- A guardian sends a changed guardian backup again at most once a day,
  when a digest of what it holds has changed since the last send, and
  never in a duress session (vauchi/private#796).
- A guardian's return to a recovering identity travels as its own ratchet
  message kind, `0x0d`, in the guardian-backup pieces. The receiver keeps
  it as a returned backup (migration v97, encrypted at rest), never as a
  designation (vauchi/private#796).
- A guardian hands its share and the backup back only to the new key of a
  recovery claim it vouched for within the claim's maximum age (migration
  v98, `vouched_claims`) (vauchi/private#796).
- The hand-back follows the recovery meeting's exchange and stays owed
  until it can be sent; `sync()` retries it (vauchi/private#796).
- Guardians form groups as the owner adds them: a group holds any number
  of members, at most nine guardians in all, and the backup is split over
  the groups. Turning on recovery trust asks which group the contact joins
  (vauchi/private#796).
- The owner may seal the guardian backup under a recovery passphrase, set,
  changed or removed on the recovery screen, so the guardians' shares alone
  open nothing (vauchi/private#796).
- A guardian keys what it keeps by a tag, never by the designator's id
  (vauchi/private#796).
- The new phone's recovery screen restores the backup its guardians handed
  back, labels and the fields they show included (vauchi/private#796).
- After a social recovery, the new phone offers each restored contact a
  rekey in the mailbox it already polls, again each day until answered.
  A contact keeps an offer for review only when its proof names the offer's
  identity. Accepting moves the contact, with everything that names it, to
  the new key in one transaction (vauchi/private#796).
- `test:formal` proves the Tamarin model of the #788 v2 device-link
  candidate and its broken variants (vauchi/private#788).
- Core's release publishes a signed Linux x86_64 `libvauchi_platform.so`
  (`vauchi-platform-host-linux/<version>`) for consumers' JVM tests, so
  binding repositories stop building Core (ADR-025, vauchi/private#972).
- Core verifies its Android library is reproducible
  (`verify:reproducible-android-so`, advisory). The job moved from android
  (vauchi/private#972).

### Changed

- `verify:downstream-rust` is gone. It built each consumer's own pinned
  Core, so it said nothing about the merge (vauchi/private#1051).
- Core's blocking cross-cutting CI job runs `check-adr-constraints.sh`
  (no Platform trait, no hardware crate dependency, no hardware trait or
  mock, no `Transport` generic). It now fails rather than skips when a
  pinned check script is missing (vauchi/private#972).

### Removed

- **Breaking:** `AccelerometerBackend`, `AccelerometerVerifier`,
  `MockAccelerometerBackend`, `AccelerometerSample`, `BLEProximityVerifier`
  and `MockBLEVerifier` leave `vauchi-core`. They had no shell
  implementation and no production constructor (ADR-031, SC-64,
  vauchi/private#972). `ProximityVerifier` stays.

## [0.97.0] — 2026-11-02

### Added

- Prepared surfaces carry the theme's font families in their
  presentation tokens (`PresentationTokens.fonts`, contract v0.96.1),
  so display shells render the theme's fonts from the batch
  (ADR-078 step 4c, vauchi/private#1029).
- Core ends the BLE advertising it started when the exchange screen is
  left, with `Command::BleStopAdvertising` (contract v0.96.0,
  vauchi/private#770).
- Designating guardians sends each its share and the backup in 48 KB
  mailbox pieces that reassemble against the backup's hash, as ratchet
  message kind `0x0b` (vauchi/private#796). A Core before 0.97.0 does
  not know the kind.
- A Core release bumps e2e's `Cargo.toml` and `ci/pins.env` in one MR;
  protocol-path MRs run the e2e smoke on their own commit, which warns
  when the pinned set is behind Core (vauchi/private#1032,
  vauchi/private#1034).

### Changed

- Core pins `vauchi-contract` at v0.96.2. Contract tags are separate
  cargo sources, so every repository linked into one binary pins the
  same tag (ADR-078 decision 6).
- `rqrr` comes from the fork in `vauchi/utils/rqrr` (tag
  `v0.11.0+vauchi.1`) instead of `vendor/rqrr`; a lock-file test
  guards it.
- Core's copy of the shell fixtures is gone; they live in
  `vauchi/contract`, and the regeneration tests write there.

### Fixed

- A trust change and the guardian backup it re-splits are one change
  (vauchi/private#796).

### Removed

- The `audio-cpal` feature and `exchange::CpalAudioBackend`: the cpal
  audio port lives in `vauchi/linux-hw` (0.96.0, ADR-077); linux-gtk
  reads it from there since linux-gtk!285.

## [0.96.1] — 2026-11-02

### Fixed

- A field hidden from a contact on one device and permitted again on
  another reaches the contact again. Since 0.95.0 the receiver ordered
  an addition by the field's own `updated_at`; a field permitted again
  is unchanged, so that time predated the removal and the receiver
  skipped it. An addition now takes the later of its field time and its
  signed delta time, and a held old addition stays skipped
  (vauchi/private#1031).

## [0.96.0] — 2026-11-02

### Added

- The relay wire has a published schema: `vauchi-protocol/schemas/`
  holds a JSON Schema of every `/v2` request and response type and one
  example per type, generated from the types behind the `schema-gen`
  feature with the parser's length and item bounds written in.
  `wire_schema_tests` proves each bound against the parser and fails
  when the committed files drift from the code; the specification
  mirrors and validates them (vauchi/private#119).

### Changed

- The shell protocol is a crate of its own: `Command`, `Event`, their
  sub-types, the executor contract, the exchange types and `NetworkCost`
  live in `vauchi-contract` (`vauchi/contract`, ADR-078), and Core
  depends on it at `v0.95.1`. `vauchi_core::platform`,
  `vauchi_core::exchange_types` and `vauchi_core::settings::NetworkCost`
  re-export them at their old paths, so no consumer changes an import.
  The contract's enums are exhaustive: a new variant fails a consumer's
  build instead of falling through a wildcard arm.
- The fixture corpus and the domain-vocabulary boundary test live in the
  contract repository; `vauchi-app` returns the crate's fixtures and
  Core's `validate:schema` job is gone (contract!4, core!2145).

### Removed

- `vauchi-hardware` left the workspace for `vauchi/linux-hw` as
  `vauchi-linux-hw` 0.95.0, on the contract alone (ADR-077 items 2 and
  11, core!2146). A consumer that pinned it from Core's tag pins
  `vauchi-hardware = { package = "vauchi-linux-hw", git =
  "https://gitlab.com/vauchi/linux-hw.git", tag = "v0.95.0", version =
  "=0.95.0" }` instead; its API is unchanged.

## [0.95.0] — 2026-11-01

### Added

- Core routes each command to the display shell or the OS's hardware
  shell (ADR-077): `Command::target()` names the shell of every variant,
  and a hardware shell attaches by sending
  `Event::HardwareCapabilitiesReported`. From then on the hardware
  commands go out in a separate `hardware` field of the C ABI and
  UniFFI batches and wakeup envelopes; a shell that never reports keeps
  receiving every command in `commands`, as before. A report made while
  storage is locked carries over to the engine that opens. A hardware
  shell reports a missing permission with `Event::PermissionRequired`,
  the display shell asks with `Command::RequestPermission`, and
  `Event::PermissionGranted` rebuilds the transports. With a hardware
  shell attached, a camera request becomes `Command::CameraViewport`
  for the display and `Command::CameraCapture` for the hardware, joined
  by one preview id, and `Command::CameraStop` ends the capture when its
  screen goes or a photo is answered (vauchi/private#770).
- Settings → Privacy & Data → View My Data opens the "what we store"
  screen: what this device holds, counted when it opens (card fields,
  contacts, devices, queued updates, the database's size), what the
  relay holds and who runs it during the alpha (ADR-037 addendum), that
  everything is end-to-end encrypted, and a link to the public security
  review. The row existed and did nothing (vauchi/private#86).
- The emergency broadcast (ADR-036) has a Core screen: Settings →
  Security → Emergency Broadcast picks up to ten trusted contacts, the
  message and the location choice, and sends the alert after a question
  that closes by itself after five seconds. A repeat within a minute is
  refused with the seconds left; who receives the alerts changes only
  after the session PIN. `Vauchi::emergency_broadcast_cooldown_remaining_secs`
  tells a screen how long to wait (vauchi/private#895).
- Blocking a contact works as ADR-056 decides: the contact leaves every
  group (unblocking does not put them back) and the emergency trusted
  list, and `Vauchi::block_contact_and_report` optionally sends the one
  final update that empties my card on their device, reporting what it
  did. The app's contact screen offers Block and Unblock, with the wipe as
  a choice in the question before blocking (vauchi/private#889).

### Changed

- The relay purge body carries no `recipient_id`: the relay erases the
  mailbox addressed by the signing key, and a body-chosen mailbox let
  any key pair empty any mailbox whose token it held (vauchi/private#944).
  `HttpTransport::purge` and `purge_scoped` lose the parameter; an old
  client's field is read past.

### Fixed

- In-person exchange: a Glance displayer spends its OOB nonce on the
  first accepted KeyOffer (vauchi/private#892) and closes its own
  60-second window; an exchanged contact carries the clock's timestamp,
  one QR side emits audio first, a confirmed proximity is not lowered,
  and a QR contact is named after the peer's QR (vauchi/private#948). A
  repeat exchange refreshes the card but never rekeys an existing
  contact, and a BLE card repeats its handshake's exchange key
  (vauchi/private#941).
- Duress: the storage file does not tell whether a duress PIN exists,
  and a duress session journals only cover items for linked devices
  (vauchi/private#947).
- Recovery: the parsers take exactly their bytes, a guardian token is
  under the voucher signature (vauchi/private#930), a tenth
  recovery-trusted contact is refused (vauchi/private#929), the relay
  stores a recovery proof sealed (vauchi/private#936), a revoked
  contact's tombstone keeps what helpers need to vouch
  (vauchi/private#935), and a proof older than 192 hours from its
  earliest voucher is refused (vauchi/private#959, vauchi/private#926).
- Sync and keys: a link bootstrap is signed for its card and exchange
  (vauchi/private#942), the ratchet keys a sender's previous chain by
  the generation its messages carry (vauchi/private#943), fetch padding
  derives from the seed and the day (vauchi/private#946), and card
  delivery binds identities to authenticated peers, keeps field order
  and rolls back a failed receive (vauchi/private#925).
- A refused value's error stays when focus leaves the field
  (vauchi/private#845).

## [0.94.1] — 2026-10-30

### Fixed

- A new identity's first sync reads its mailboxes for two days instead
  of catching up the whole retained window: `create_identity` records a
  receive checkpoint at today. Since 0.94.0's one-day fetch batches, the
  catch-up sent about 100 OHTTP requests and tripped the outer relay's
  per-address limit (vauchi/private#912). An identity set on a new
  install still catches up.

### Added

- Requests to the outer OHTTP relay are paced: 25 go out at once, then
  20 a second (`network::request_pacer`, on the client's injected clock
  and sleeper; `Vauchi::with_ohttp_pacer` replaces it), so a long
  catch-up stays under the relay's limit (vauchi/private#912).

## [0.94.0] — 2026-10-29

### Added

- `Command::DirectSend` carries a `DirectEndpoint`: the DNS-SD service
  type, port, fallback host and the browse and I/O deadlines for the USB
  cable / local TCP swap. Shells execute it instead of their own
  constants; JSON without the field decodes to Core's defaults
  (vauchi/private#764).
- `vauchi-hardware` shares its scripted BlueZ for hosts' tests behind the
  `fake-bluez` feature; `FakeBlueZ::start` takes the socket directory from
  the caller (vauchi/private#770).

### Fixed

- An NFC reader that reports every response, as `NfcActivate` asks, no
  longer ends the exchange on SELECT's bare `90 00`: the initiator waits
  for the response to its last frame (vauchi/private#764).

### Changed

- The demo tips, their Dismiss action, the backup reminder toast and six
  help answers render in the active locale instead of English
  (vauchi/private#878, #832, #863). `DemoTip` and `DemoContactCard` now
  carry locale keys (`title_key`, `content_key`, `tip_title_key`,
  `tip_content_key`). `MobileDemoContact` keeps translated `tip_title` and
  `tip_content` fields. The privacy tip no longer says data never touches
  a server: relays carry the encrypted messages.

## [0.93.0] — 2026-10-27

### Added

- `vauchi-hardware` discovers BLE peers on Linux through BlueZ over D-Bus,
  one bus connection per scan with a bounded signal queue. It reports raw
  advertisement observations; Core decodes them (vauchi/private#770).
- `host_discovery()` returns the discovery backend for the OS a host runs
  on: BlueZ on Linux, and `HardwareUnavailable` on systems without a
  backend yet, so CLI, TUI and GTK need no change when the macOS or Windows
  backend lands (ADR-075).

## [0.92.0] — 2026-10-27

### Added

- Native application menus and bounded file-picker requests prepared by Core.
  Executors can opt into correlated file results, cancellation and localized
  errors. Qt's native import migration requires this contract.

### Fixed

- Cancelled file-picker results cannot satisfy a later request after an
  executor opts into correlation. Native file errors use Core's localized copy.
- BLE discovery advertises a fresh attempt token instead of an identity-key
  prefix. Form dialogs include validation errors in their input presentation.
- Finishing onboarding starts the "Vauchi Tips" demo contact in Core, so
  its banner shows on Contacts. The mobile shells' own start wrote a file
  the banner never reads; `DomainCommand::InitDemoContactIfNeeded` is no
  longer needed after onboarding (vauchi/private#762).

## [0.91.0] — 2026-10-27

### Added

- `Event::RefreshRequested { surface_id }`: a shell reports the platform's
  refresh gesture on a surface; Core validates the surface as for
  `BackRequested`, then syncs through its timing gate and presents the
  outcome, as the sync chip does. Coming back online (`set_network_online(true)` after
  `false`) re-sends the heartbeat's `ScheduleWakeup` at once
  (vauchi/private#762).

### Changed

- Core keeps the language and theme pick itself, in a file in the data
  directory it is opened with, outside the vault, so it applies before
  storage opens and no shell stores it. The UniFFI and C ABI bindings do
  this for every shell they open; a shell that drives `AppEngine`
  directly calls `keep_restorable_state_in(data_dir)` (as for
  `start_content_updates`). `Command::SaveRestorableState` is emitted only
  for an engine without a data directory (vauchi/private#814, #267).

### Fixed

- Text colours Core sends reach WCAG AA (4.5:1) on the surfaces they are
  drawn on, in every theme: a faint `text`, `text_muted` or
  `text_on_accent` is mixed toward black or white just far enough. Seven
  bundled pairs fell short (default-light, catppuccin-latte,
  solarized-dark and -light, gruvbox-dark), and a downloaded theme could
  too (vauchi/private#814).
- Restore from Settings on a device that already has an identity no
  longer offers "Replace Identity?" and then always fails: a backup
  restores only into an empty app, and the wizard now says so and names
  Emergency Wipe (vauchi/private#819).

## [0.90.0] — 2026-10-26

### Added

- `Event::WakeupFired` lets a shell report a timer firing through the
  canonical event channel. Core returns due notifications as
  `PostNotification` commands, preserving their opaque replacement IDs,
  together with the next wakeup and pending presentation commands. A shell
  must execute native notification commands before adopting this event;
  legacy notification collection remains compatible.
- Every surface carries the active theme's colours:
  `PresentationTokens.colors` (`PresentationColors`, `#rrggbb` by generic
  role; optional roles are `null` when the theme leaves them out). A pick
  in Core's Settings colours the next surface, and a duress unlock paints
  what a normal one does (vauchi/private#814).
- `PresentationEnvironmentChanged` takes an optional `color_scheme`
  (`light`/`dark`, omitted when absent). Under "follow system" Core paints
  the default theme for it, and a switch re-presents the surface at once.
- `Command::SaveRestorableState { state }`: the shell keeps `state` in
  its own per-device storage and hands it back unchanged as the
  render-context field `restorable_state`. It carries the language and
  theme pick, so the pick applies before storage opens, on the lock
  screen too. A shell that does not keep it yet still gets the pick from
  the vault.

### Changed

- `PreparedSurface::from_screen_in` takes the `RenderContext` instead of
  a `Locale`. Rust struct literals of `PresentationTokens`,
  `PresentationEnvironmentChanged` and `RenderContext` must supply the
  new fields, requiring this minor release (`lint:semver`).
  Strict surface readers must accept `tokens.colors`.

## [0.89.0] — 2026-10-25

### Changed

- `NotificationSpec` carries an optional opaque `notification_id` so native
  executors can preserve the existing OS replacement identity. Rust struct
  literals must supply this new field; older anonymous command JSON remains
  compatible. This source API change requires the new minor release.
- The shared presentation fixture includes an `effect_commands` corpus.
  Strict fixture readers must explicitly accept that field.

## [0.88.1] — 2026-10-25

### Fixed

- A background invalidation no longer throws the duress PIN and app
  password setups back: what was typed is what gets set
  (vauchi/private#809).
- A device-link host fails with `qr_expired` instead of completing a
  link after the QR expired, and the joiner still reads a response
  waiting at its deadline (vauchi/private#808).

### Added

- CI: `test:formal` also runs the Kani proofs of the CEK-wrapped card
  update decoder and Shamir interpolation, the Tamarin card-update
  model and the Quint device-link model (vauchi/private#757).

## [0.88.0] — 2026-10-24

### Added

- `Vauchi::fetch_path` reports whether fetches go through the relay's
  delayed path, or since when the relay withdrew it (migration v85),
  and Advanced > Network shows it (vauchi/private#628).
- A device-link host that declines, times out or finds the name taken
  tells the joiner at once, with a refusal only that ceremony can
  read, and the joiner's screen names the reason; a host that leaves
  the linking screen tells the joiner the link was canceled
  (vauchi/private#780).
- Platform callbacks are bound to a cancellable operation lifetime:
  stale observations, closed inboxes and resource-budget overruns are
  rejected.
- `AppEngine` offers native shells one opaque, coalescing
  presentation-invalidation receiver, so Core decides which events
  repaint; a replacement subscription or a dropped engine disconnects
  it, and `PresentationInvalidated` returns pending notifications with
  the renderer commands (vauchi/private#764).
- The new `vauchi-hardware` crate runs native discovery in one bounded
  worker that disposes every scan on shutdown, and Core decodes raw BLE
  advertisement observations, rejecting ambiguous ones.
- Core keeps the language and theme picked in Settings and restores
  them when an engine opens; before the first pick an app's own stored
  choice applies (vauchi/private#790).
- Dev bindings built with `dev-local-content` can trust a test content
  publisher key (`VAUCHI_DEV_CONTENT_PUBLISHER_KEY`) and send OHTTP to a
  local relay's own route (`VAUCHI_DEV_OHTTP_RELAY_URL`)
  (vauchi/private#733).
- CI: `test:formal` runs the Kani parser proofs and the Tamarin
  exchange, device-link and reciprocity-confirmation models
  (vauchi/private#757), the recovery-acceptance model of both rekey
  designs and the model of social recovery with online rekeying
  (vauchi/private#796); `test:core-32bit` also runs the 32-bit
  integration tests (vauchi/private#784).

### Fixed

- A voucher signed by either key of a recovery, the lost device's old
  key or the new one, is refused and never counted, so whoever holds
  the lost device cannot vouch for its own recovery
  (vauchi/private#797).
- On a device with biometrics, the device or login password no longer
  passes the OS check that guards export and the first app password:
  `CreateUserPresenceSecret` carries a `binding` (`biometry` or
  `device_credential`) that Core picks from `biometric_type`, export
  there needs an app password, and a lost or unavailable enrolment is
  refused and counted as a miss, with restore or re-link as the way
  back. Shells report a missing item as the new
  `UserPresenceSecretMissing` event. A duress session leaves the
  enrolment alone (vauchi/private#778).
- An open Edit Display Name, Edit Field or Edit Contact form keeps what
  was typed when a background sync invalidates the screen, instead of
  saving the stored value (vauchi/private#799).
- A guardian vouches only for a recovery claim that names one of their
  contacts and carries that contact's key; the vouch screen names the
  contact, and claims and vouchers carry the time
  (vauchi/private#708).
- A display name is limited to 100 characters everywhere: creating an
  identity refuses a longer one, renaming counts characters instead of
  bytes, and the exchange QR accepts any name the card accepts, up to
  400 bytes; `ExchangeQR::to_qr_image_string` now returns a `Result`,
  `SerializationFailed` for a payload past QR capacity, instead of
  panicking (vauchi/private#802).
- A new device refuses a linked seed whose identity is not the one the
  scanned QR names (vauchi/private#789).
- A QR timestamp near `u64::MAX` counts as expired instead of
  overflowing and aborting the app (vauchi/private#795).
- The sync payload and recovery voucher parsers compare a declared
  length without wrapping on a 32-bit `usize` (vauchi/private#784).
- Completed and backpressured hardware observations are kept, and a
  rejected payload is returned for a bounded retry.
- Tokio is required at 1.53.3 or later for RUSTSEC-2026-0386.
- The fuzz nightly replays coverage without ASan, whose odr check
  aborted every replay on bundled sqlite3 (vauchi/private#787).
- The parsers of untrusted input deny `clippy::arithmetic_side_effects`,
  `clippy::indexing_slicing` and `unwrap`/`expect`/`panic`: declared
  lengths slice with bounds checks, fixed headers are read as checked
  arrays, an imported contact yields no sync data instead of panicking,
  and chain and ratchet generations stop at `GenerationLimitExceeded`
  instead of wrapping (vauchi/private#761).
- A native callback is delivered serially, and BLE carriers keep their
  width with a disposal that is safe under cancellation.

### Changed

- Core is licensed AGPL-3.0-or-later; versions up to 0.87.0 stay
  available under GPL-3.0-or-later (vauchi/private#798).

## [0.87.0] — 2026-10-23

### Added

- Content updates: Core asks the relay for content gzipped, so locale
  files fit through the OHTTP relay; a setting chooses whether updates
  also run in the background; and `Command::ReloadTheme` asks the
  shell to reload its theme when an update brings new themes
  (vauchi/private#733).
- CI runs Core's library tests with a 32-bit `usize` (vauchi/private#767).

### Fixed

- A content update no longer rebuilds a live device-link screen, which
  dropped the code on screen and refused the host's Confirm
  (vauchi/private#758).
- A device name already linked is refused before the confirmation codes
  are shown, and the screen says to rename the new device
  (vauchi/private#671).
- A first app password waits for the OS user-presence check
  (vauchi/private#766).
- Unpadding checks the declared length without adding to it
  (vauchi/private#756).
- Shells read the themes in effect, so a CDN theme picked in Settings
  applies (vauchi/private#733).
- ureq is capped below 3.5, whose unversioned transport API TLS pinning
  uses (vauchi/private#752).

### Changed

- Relay trust is separated from the network and storage adapters, and
  core layer violations are removed with the public aliases kept
  (vauchi/private#760).

## [0.86.0] — 2026-10-22

### Added

- C ABI: `vauchi_app_set_render_context_json` lets linux-qt and windows
  push the system language, so Follow system renders it there too. A
  push made while storage is locked applies to the engine that opens
  (vauchi/private#721).
- Social networks come from data: the CDN's networks file, validated
  whole or not at all, else the bundled 38. A network resolves from its
  id, an alias or its name in any case; username rules and profile
  links come from that data, and a profile link names the host it opens
  (vauchi/private#734).
- A social field stores its network id, and shows the network's
  current name on the own card, contact detail and exchange preview
  (vauchi/private#734).
- A language published on the CDN needs no Core release: `Locale` holds
  any 2-3 letter ISO 639 language subtag, a locale file's `_meta` names
  its language, and Settings offers English first, then every loaded
  language and every language the verified manifest lists. A listed
  right-to-left language is not offered while no frontend mirrors its
  layout. Screens re-render once a picked language's file arrives
  (`AppEngine::reload_locales`, vauchi/private#733).
- Cached CDN content is stored gzipped, about a quarter of its size; a
  stored file that does not inflate, or inflates past the download
  limit, downloads again (vauchi/private#733).
- The app password clears a user-presence enrolment whose sealed secret
  was lost, so the device seals a fresh one the next time the OS check
  is used (`Vauchi::forget_user_presence_secret`, vauchi/private#739).
- Bindings: `MobileEvent` gains `UserPresenceSecretCreated`,
  `UserPresenceSecretRevealed` and `UserPresenceCheckCancelled`, so shells
  answer the user-presence commands through `hardware_event_json` instead
  of writing the JSON themselves (vauchi/private#740).

### Changed

- Protocol: card updates carry the network id, with payload version
  0x08 and the delta signature domain `vauchi-delta-v3`. Core 0.86.0
  and older Cores report each other's card updates as an unknown
  payload version; there is no backward compatibility
  (vauchi/private#734).
- Content: a manifest's locale entries may name their language
  (`name`, `english_name`, `is_rtl`). Older Cores fail to verify a
  manifest that carries them (vauchi/private#733).
- Bindings: `get_string`, `get_string_with_args`, `get_locale_info` and
  `get_aha_moment_localized` take a language code, and
  `parse_locale_code` returns one. A malformed code reads English
  (vauchi/private#733).

### Removed

- Bindings: `PlatformAppEngine.new` (the constructor taking a storage key
  the shell kept) and `setPlatformKeychain` are gone. Every shell opens
  Core with `openWithKeychain`, so every key that opens the data lives in
  the keychain and a shred deletes them all (vauchi/private#580).
- Bindings: `MobileLocale` is gone; locales cross the binding as
  language codes (vauchi/private#733).
- Core's table of five language names is gone; names come from the
  locale files (vauchi/private#733).

### Fixed

- Settings, and screens built before the shell first reports the system
  language, render in that language under Follow system; suggested
  groups render, and are created, in the onboarding language
  (vauchi/private#721).
- CDN locales and themes cached by an earlier run are in effect after a
  restart (vauchi/private#736).
- A downloaded locale or theme catalog that does not load is not cached
  and is retried; a cached one that does not load at start is dropped
  and downloads again (vauchi/private#747).

### Security

- Leaving a verified data export ends it: reopening Privacy, or Back
  from an export step, returns to the Privacy overview, and the next
  export asks for the app password or the OS check again. Before, a
  cached Privacy screen reopened on the format choice with no new check
  (vauchi/private#750).

## [0.85.0] — 2026-10-21

### Added

- Deleting the identity asks whether recovery stays possible: keep the
  relay's list of trusted contacts, or erase everything. Someone with no
  trusted contacts is not asked and erases everything. The choice waits
  out the seven-day grace period with the schedule, and linked devices
  keep it (vauchi/private#711).
- The deletion run purges the relay after the revocations and before the
  local wipe, with a fresh signed purge that carries the recovery choice
  in its signed bytes (`Vauchi::purge_relay_data`). A failed purge is
  logged and the local deletion continues (vauchi/private#711).
- Protocol: the purge request gains an optional `erase_guardian_set`,
  and recovery proof uploads carry the uploader's key, a timestamp and
  a signature (`recovery_store_owned`). Both are omitted when unset, so
  older relays read them as before (vauchi/private#711).
- Every data export asks the user to verify first: the session password,
  or without an app password the phone's own check through a
  keystore-sealed secret. The user then picks an encrypted file, vCard
  or JSON. The vCard export names each contact's Vauchi id and kind, and
  a re-import matches by it (vauchi/private#712).
- Tapping a contact's phone, email, website, profile or address opens
  it; Core builds the map link for the chosen provider and dialable
  phone links (vauchi/private#709).
- Background sync draws its gaps from an exponential schedule around
  15 min (1–60 min), and the shell reports the OS's background budget
  as `Event::BackgroundBudgetObserved { window_secs, runs }`. The
  scheduler tick names the next background run within that budget. The
  report answers with the next background run, so closing the app
  re-arms it, and a changed budget brings the sync deadline forward to
  that run (vauchi/private#603).

### Fixed

- TLS rejects certificate paths through the distrusted emSign
  intermediates: rustls-webpki 0.103.16, webpki-roots 1.0.10 and
  webpki-root-certs 1.0.10 (RUSTSEC-2026-0382, RUSTSEC-2026-0381,
  RUSTSEC-2026-0383).
- A second scanner's offer can no longer replace the first scanner's
  BLE commitment (vauchi/private#705), and a Glance displayer latches
  the link whose offer it accepts, not the last one to connect
  (vauchi/private#706).
- Delayed mailbox fetches keep their request's routing context: response
  tokens are accepted only from that request, and the context is bounded
  to the requested chunk and released afterwards.
- `bump:consumer-pins` retries a consumer push that was declined once
  (vauchi/private#704).

## [0.84.1] — 2026-10-18

### Fixed

- A completed BLE exchange releases its link: the initiator, which
  completes last, disconnects after its reciprocity ack. The dialling
  phone no longer keeps the link up on its Success screen, which made the
  other phone's next Glance stick on "Exchanging" (vauchi/private#673).
  iOS also needs vauchi-platform-swift 0.84.1, which decodes the
  addressed `BleDisconnect`.

## [0.84.0] — 2026-10-17

### Added

- Fetches and acknowledgements switch to the outer relay's delayed path
  when it advertises one (`Vauchi-Ohttp-Delay-Window`, 1–3600 s), so the
  gateway no longer sees a fetch when the client connects. The window is
  kept per outer relay (storage migration v83), a waiting sync waits it,
  and a relay that stops advertising returns its clients to the
  synchronous path. `RelayConfig::ohttp_delayed` stays as a force-on
  switch (vauchi/private#628).

### Fixed

- A link responder times out while retrieving the other card, not only
  while polling: an accepted expired link ends in "Link Failed" instead
  of waiting forever (vauchi/private#697).
- Contacts lists the contacts right after the search field; the "Also
  search" toggles follow the list, so a small phone no longer shows an
  apparently empty tab (vauchi/private#698).

## [0.83.0] — 2026-10-16

### Changed

- Password-protected full backups write version 6, preserving group
  visibility and presentation overrides, explicit contact sharing choices
  and contact lifecycle state. Restore still reads legacy version 3;
  older readers explicitly reject version 6.

### Fixed

- Full restore validates snapshot contents before changing storage and
  commits the restored state in one transaction. Failed imports leave a
  fresh installation uninitialized (vauchi/private#64).
- Recovery-proof upload validates the stored vouchers and posts the proof
  through the configured relay transport. A failed upload retains recovery
  progress for retry (vauchi/private#265).

## [0.82.1] — 2026-10-14

### Fixed

- `LinkExchange` and `LinkExchangeProgress` are exported from `api`
  (vauchi/private#670). 0.82.0 re-exported them only under the crate's
  private `api::vauchi` module, so no consumer could name them and the
  CLI's `vauchi exchange link` could not build against it.

## [0.82.0] — 2026-10-14

### Added

- Link-mode exchange as a domain API (vauchi/private#670):
  `Vauchi::start_link_exchange`, `accept_link_exchange` and
  `advance_link_exchange` run the ceremony the apps run, so a shell without
  the presentation protocol (the CLI) can share or accept a link.
- `Vauchi::resolve_own_field_id` names an own entry by id or by a label
  only one entry has; a label several entries share is refused with their
  ids (vauchi/private#651).
- `Vauchi::time_until_sync_due` reports how long until the next sync is
  due (vauchi/private#603).
- A Glance QR opened from the camera continues the exchange, and the
  consent screen names a link's sender, marked unchecked
  (vauchi/private#277).
- A confirmed contact answers a peer still waiting for confirmation with
  a new reciprocity payload (`0x07`, signed under its own domain), so a
  lost confirmation no longer leaves the peer re-sending on every sync
  (vauchi/private#663).
- Device-sync logs count journaled, sent, decoded and accepted items
  (vauchi/private#659).
- Multi-stage sessions log own and peer frame counts at finalize
  (vauchi/private#450).

### Changed

- The heartbeat wakes when the drawn sync gap ends instead of on its 30 s
  beat, so the exponential schedule reaches the relay (vauchi/private#603).
- A registry push is re-sent only after a message from the contact or a
  registry change, not on every sync (vauchi/private#662). Migration v82
  adds `registry_activation.repush_allowed`.
- One personal-note format: plain text, encrypted at rest by storage.
  `add_personal_note` stores it and journals it; notes written under the
  contact's shared key still read (vauchi/private#452).
- A waiting delayed sync stops only after the outer relay's delay window
  (`RelayConfig::ohttp_delay_window`, 900 s by default), so its last
  connection does not reveal the forward time (vauchi/private#628).
- The Advanced wipe group reads "Erase data", and the wipe leaves the
  privacy overview (vauchi/private#655, vauchi/private#279).

### Fixed

- A same-second owner-device change arriving in a later sync applies
  (vauchi/private#659).
- Own-card device sync matches entries by id, the apps' visibility toggle
  reaches linked devices, and re-stamps journal nothing
  (vauchi/private#649).
- A device link carries the owner's contacts and own card
  (vauchi/private#658); a linked device syncs before it has contacts, and
  a platform wakeup syncs when due (vauchi/private#648).
- Personal notes saved or deleted in the app reach linked devices
  (vauchi/private#452).
- An emergency alert to a contact not yet heard from is genesis-sealed
  instead of skipped (vauchi/private#633).
- A failed Glance no longer offers to switch to Glance
  (vauchi/private#669); a Glance link opened while Glance shows restarts
  the radio (vauchi/private#672); equal advertised BLE tokens make both
  devices dial (vauchi/private#275).
- After a shred, the reopened engine waits for in-flight calls, drops late
  events for the old screen, and keeps its surface revisions and window
  (vauchi/private#293).
- Device-link request and identity bytes parse through a checked cursor;
  rekey fails on a ciphertext it cannot decrypt (vauchi/private#286).
- Group changes reach the cached Exchange picker (vauchi/private#653);
  the sync chip and backup frequency render in the screen language
  (vauchi/private#423); the screen catalog renders at each shell's own
  size (vauchi/private#420).

## [0.81.0] — 2026-10-12

### Added

- Exchange links and QRs open a landing page for people without the app
  (vauchi/private#277). A link is `https://vauchi.app/x#pk=…&n=…`, with
  the sender's name as `nm=<base64url>` (cut to 64 bytes) when the share
  screen makes it; a QR shows `https://vauchi.app/x#q=<base64url>` through
  `ExchangeQR::to_qr_url` and `OobBootstrapQr::to_qr_url`. The payload stays
  in the URL fragment, which browsers never send to a server.
- Delayed fetch and acknowledgement through the outer relay (#628), off by
  default (`RelayConfig::ohttp_delayed`): a sync posts its fetches under a
  ticket and collects the answers on a later sync. Sends stay
  synchronous. `Vauchi::sync_collecting_delayed` waits within one call for
  the answers it posted, for processes that sync once and exit.

### Changed

- The link and QR parsers accept the https form and the old forms
  (`vauchi://exchange?…`, the raw QR payload, `wb://` on the C ABI), so
  links and codes from older apps still work. A payload under another
  host, path, scheme or parameter is rejected, and a scanned QR over
  4 KiB is refused before decoding. `parse_exchange_deep_link` answers
  `InvalidHost` for an https URL off `vauchi.app/x#`.
- The C ABI's `vauchi_exchange_generate_qr` returns the https URL instead
  of `wb://…`. USB and radio payloads keep the raw form.

### Removed

- Duress alerts (#636, ADR-032 amendment 2026-10-11): a duress unlock
  sends nothing. `AlertKind::Duress`, the `DuressAlertReceived` event, the
  duress notification category and activity-log entry, `DuressSettings`
  with its store and API, and the platform's `ConfigureDuressAlerts` /
  `GetDuressSettings` commands are gone. Duress setup ends at the
  confirmed PIN; migration v81 drops `duress_settings`. A received duress
  alert no longer decodes.

### Fixed

- The exchange picker starts only the modes it offers (private#271); a
  mode removed from the picker cannot be started through its id.
- A delayed sync's send phase no longer collects, and drops, delayed fetch
  answers (#628); pending tickets are bounded, an answer that fails to
  open is reported, and a token registered while a fetch is pending is
  fetched in the same cycle.

## [0.80.2] — 2026-10-11

### Fixed

- A locked session refuses every navigation until it is unlocked
  (vauchi/private#639). Entering the lock screen locks the session; only
  the password, or a biometric unlock without a duress PIN, opens it.
  Until then no navigation or surface switch leaves the lock screen,
  whatever asks for it. An engine built over a Vauchi already opened with
  the password starts unlocked.
- The duress-setup entry flow asks for the app password first when it is
  not given; a duress PIN could be set without knowing it.

## [0.80.1] — 2026-10-11

### Fixed

- Back never leaves the lock screen (vauchi/private#639). Locking pushed
  the screen it covered onto the navigation history, so a Back press
  returned there without the password. The lock screen now offers no
  Back, a Back request there answers as at any root screen, and every
  other Back works as before.

## [0.80.0] — 2026-10-11

### Removed

- `Command::SetAuthenticationRequirement` and `AuthenticationRequirement`
  (vauchi/private#591). Core acts on a biometric unlock itself since
  0.79.0, so shells have nothing to apply; iOS and Android dropped their
  app-password screens. Off the lock screen a biometric unlock now answers
  an empty batch.
- The unsigned OHTTP key bootstrap (vauchi/private#288, plan 7.5). Core
  never requests `GET /v2/ohttp-key`: the key comes only from the signed
  record under the relay's anchor, and a relay without an anchor fails
  closed. `HttpTransport::fetch_ohttp_key` and `OhttpConfig::key_ttl_secs`
  are gone; `probe_ohttp_forward_hop` takes the anchor and the current
  time and verifies the signed record.
- `PurgeRequest`, `PurgeResponse` and their `MessagePayload` variants from
  vauchi-protocol, unused since the HTTP purge (vauchi/private#574).
- The identity-wide self mailbox token; device sync uses the
  recipient-specific token only (vauchi/private#574).

### Changed

- Background syncs follow exponential gaps around 60 s, clamped to
  10 s–5 min, whether or not the app is open (vauchi/private#603).
  `SyncConfig::next_sync_interval` replaces `jittered_sync_interval`, and
  `sync_interval_min_ms`/`sync_interval_max_ms` replace
  `sync_interval_jitter_percent`.
- A vCard nickname becomes the contact's own nickname; `ContactCard` has
  no nickname and its `schema_version` is required (vauchi/private#574).

### Fixed

- The encrypted personal-data export follows the auth mode
  (vauchi/private#616): under the duress PIN it held the real contact
  book. `Vauchi::export_personal_data_encrypted` replaces
  `export_encrypted(storage, …)` for callers holding a `Vauchi`.
- Reads keyed by a real contact's id answer as unknown under the duress
  PIN (vauchi/private#388): shared names and avatars, nickname, custom
  avatar, personal notes, display options and delivery records, and the
  failed-delivery list keeps decoy recipients only.
- `decrypt_with_ad` accepts only ciphertext bound to associated data
  (vauchi/private#574).

## [0.79.2] — 2026-10-11

### Fixed

- The app password form stores the password as typed
  (vauchi/private#621). It echoed one `•` per character and stored the
  value that came back, so a shell typing onto Core's value saved the
  bullets as part of the password. The form now echoes what was typed, as
  the lock screen does; shells mask password inputs (#619).

## [0.79.1] — 2026-10-10

### Fixed

- A duress PIN is stored as typed (vauchi/private#618). The setup read
  every value as digits to append, so a shell sending its whole field on
  each keystroke (Android) stored `665654` for `654321`. A value is now
  the whole field: leading `•` stand for the digits Core already holds,
  digits after them are typed. Non-digits are still dropped and the
  length capped.

## [0.79.0] — 2026-10-10

### Changed

- A successful biometric prompt on Core's lock screen is acted on by Core
  (vauchi/private#591). Without a duress PIN the app opens on its default
  screen. With one, the lock screen stays, withdraws the biometric action
  and takes the password, which picks normal or duress mode. Every shell,
  macOS included, gets duress without a native app-password screen.
  `SetAuthenticationRequirement` is still sent first in the batch.

## [0.78.2] — 2026-10-10

### Fixed

- The in-app emergency wipe is the crypto-shred (vauchi/private#599): it
  deletes the SMK and the bootstrap key from secure storage, then the
  database and the data directory, so a copy of the data taken before the
  wipe no longer opens. It used to delete rows and keep every key.
- After a shred the engine reopens on a fresh install, on mobile and on the
  desktop C ABI, keeping the render context, capabilities, network state
  and event listener; it used to keep the deleted database (the desktop
  could not create a new identity afterwards).
- Settings → Advanced → Wipe All Data opens the shred screen, where typing
  WIPE runs the shred; its inline confirm deleted nothing
  (vauchi/private#598).
- A keychain callback that fails in a way the platform did not declare
  reaches Core as a keychain failure instead of aborting the process.

### Added

- `Storage::db_path`, `AppEngine::device_capabilities`,
  `AppEngine::mark_storage_shredded` and `AppEngine::take_storage_shredded`.

## [0.78.1] — 2026-10-10

### Fixed

- An upgrade whose keychain takes a write only after the person unlocks
  starts on Core's unlock screen, and the unlock finishes the move to the
  SMK. Storing the SMK used to turn the keychain's answer into a
  configuration error, so the app failed to start (found on a device,
  vauchi/private#580).
- Storing the SMK classifies keychain failures as loading keys does: any
  failure other than a lock or a lost key offers Try again, including a
  desktop keyring that does not answer (ADR-045).

## [0.78.0] — 2026-10-09

### Fixed

- A locked start answers the shell's environment with a presentation
  profile, and the engine it opens after the unlock gets the environment the
  shell reported, so shells that wait for a profile no longer show a spinner
  on a locked start or right after the unlock (vauchi/private#580).
- When the unlock prompt opens a locked start, the first batch carries
  `SetAuthenticationRequirement`: `app_password` when a duress PIN is set
  up, so the app-password screen is no longer skipped (ADR-032,
  vauchi/private#580).
- Rekey works with imported contacts and with contacts whose card is under
  a CEK; either one used to fail the whole rekey, including the boot path
  that finishes the SMK move (vauchi/private#585).
- An imported contact's vCard UID is stored encrypted, with a keyed hash for
  the duplicate-import lookup (migration v80, vauchi/private#579).

### Removed

- `Vauchi::migrate_contacts_to_cek` and
  `Vauchi::migrate_field_centric_visibility`, one-shot upgrade routines for
  installs that predate them; no consumer called them (vauchi/private#572).

## [0.77.0] — 2026-10-09

Crypto-shredding now holds on mobile and desktop (vauchi/private#580 and
vauchi/private#581): every key that opens the database lives in the
platform keychain, and a shred deletes them all.

### Added

- Storage key check (migration v75): storage opens only under the key its
  data is encrypted with; `StorageError::WrongKey` otherwise.
- `PlatformAppEngine::open_with_keychain(data_dir, relay_url,
  shell_storage_key, keychain)` with `HandedOverSecret { handle, secret }`
  (ADR-043 Amendment 7); `Command::ForgetStoredSecret { handle }` tells the
  shell when it may delete a handed-over key.
- Locked start: a keychain that needs authentication, is unavailable, or no
  longer opens the data starts on Core's storage-lock screens (unlock, Try
  again, confirmed Start over) instead of failing construction — on mobile
  and in `vauchi_app_create_with_keyring` (desktop).
- `KeychainError::AuthenticationRequired` / `KeyInvalidated`;
  `StorageError::SecureStorageLocked` / `SecureStorageKeyInvalidated` /
  `SecureStorageUnavailable`.
- `vauchi_core::api::storage_reset::delete_unreadable_data`.

### Changed

- With secure storage, boot keeps a bootstrap key before an identity
  exists, moves the data to the SMK-derived key at identity creation or the
  first boot after an upgrade, and finishes a move a crash interrupted.
- Every shred deletes the bootstrap key with the SMK.

### Fixed

- A shred uses stored pre-signed messages only if the current identity
  signed them (vauchi/private#582).

Entries for 0.52–0.76 were not kept; see the git history.

## [0.51.21] — 2026-05-28

### Added

- `Component::Indicator { id, label, kind, action_id, a11y }` —
  generic ongoing-status primitive for chrome (sync / offline /
  backup / update). Distinct from `Component::StatusIndicator`
  (screen-body in-progress status); Indicator is chrome-positioned.
  `IndicatorKind`: `Active` / `Error` / `Neutral` / `Busy`
  (presentation-shaped semantic-color roles). `action_id` optional —
  tappable when present, display-only when `None`.
- `Component::SectionedActionList { id, sections: Vec<Section> }` —
  structured menu primitive (multiple labeled groups of tappable
  items). Distinct from `Component::ActionList` (flat menu); section
  grouping is structural, not a hint, so the discriminant lives at
  variant level. `Section { id, label, items: Vec<ActionListItem> }`.

Wire-type additions only — no engine emits them yet. Renderer
additions per frontend + engine emission flips (MoreEngine →
SectionedActionList; new `apply_sync_chrome_overlay` → Indicator)
land in follow-up work.

Refs `_private/docs/investigations/2026-05-28-core-screen-composition-surface.md`.

## [0.51.20] — 2026-05-28

### Added

- `AppEngine::apply_demo_contact_overlay` injects a
  `Component::Banner` on the Contacts screen when the onboarding
  demo is active. Reserved action id `"dismiss_demo_contact"` on
  the banner clears the demo via `Vauchi::dismiss_demo_contact`
  when pressed. Exfiltrates the previously-frontend-owned demo
  banner rendering (iOS `DemoContactCard`, ~90 LOC) to core per
  the shell-purity investigation. Re-uses the existing
  `Component::Banner` shape — no new variant.

## [0.51.19] — 2026-05-28

### Changed

- `AppEngine::can_go_back()` now gates on `AppScreen::is_root()` in
  addition to `nav_history` emptiness. Roots (Onboarding + the five
  mobile bottom-nav tabs: MyInfo, Contacts, Exchange, Groups, More) are
  back-stoppers — back at a root must exit, not pop history. Fixes the
  post-onboarding gotcha where onboarding crumbs in `nav_history`
  produced a phantom back affordance at the home tab. `navigate_back`
  itself is unchanged, so programmatic back-after-tab-switch behavior
  is preserved. Resolves the "decide `can_go_back` semantics" item in
  the CoreScreenIdMap rework plan.

### Added

- `AppScreen::is_root()` — declares which screens are navigation roots
  (closed set on the enum). Single source of truth for "back exits vs
  back pops" at the screen level, so frontends never carry a tab-root
  list.

## [0.51.18] — 2026-05-28

### Added

- `PlatformAppEngine::can_go_back()` — UniFFI query returning whether
  core's `nav_history` holds a back step. Frontends drive their back
  affordance / `BackHandler` from this instead of inferring it from a
  frontend-side screen-id map. `HUMBLE_ALLOWLIST` 25 → 26 (ADR-043
  Amendment 4 legitimate: a query, not domain logic). Tier-0 item 1 of
  the CoreScreenIdMap rework
  (`_private/docs/planning/todo/2026-05-27-corescreenidmap-rework-plan.md`).
- Reserved global-chrome action id `"open_settings"`: the native
  top-bar gear forwards
  `UserAction::ActionPressed { action_id: "open_settings" }` instead of
  constructing the "Settings" screen name. Core intercepts it before
  per-screen dispatch and resolves to `NavigateTo(Settings)`, on the
  same closed-set basis as `"open_update_link"`. Tier-0 item 2 of the
  same rework.

### Internal

- Retired the dead device-link relay surface
  (`vauchi-app/orchestrator/device_link_relay.rs` 325 → 84 lines): the
  5 superseded single-call fns (`listen_for_request`,
  `create_offer_and_listen`, `poll_for_claim`, `send_and_receive`,
  `poll_for_response`) and their orphan supporting code (`create_offer`,
  `claim_and_send_request`, `send_response`, `DeviceLinkRelayMessage`,
  `DeviceLinkError`, test-only encode/decode helpers). Surviving surface
  = `DeviceLinkBroker` trait + `ClaimPayload` — the live broker
  abstraction the state machines drive (slice 32l Phase 1). Zeroed 4 of
  6 residual `core_instant_now` ratchet sites. The deprecated
  `VauchiPlatform::*` device-link methods listed in §[0.24.1] remain;
  their retirement is the separate slice 32l T3.1b work, blocked on the
  windows `VauchiNative.cs` C# consumer migration.

## [0.25.0] — 2026-04-26

### Added

- `recovery_public_key_hex_length()` and `recovery_claim_min_input_length()`
  UniFFI free functions returning `64` and `20` respectively. Frontends
  (iOS `RecoveryView`, Android `RecoveryScreen`) source these instead
  of hardcoding the magic numbers, closing the recovery-flow tail of
  §1B in
  `_private/docs/problems/2026-04-16-frontend-pure-renderer-violations/`.
  The constants live as `pub const RECOVERY_PUBLIC_KEY_HEX_LEN` /
  `RECOVERY_CLAIM_MIN_INPUT_LEN` in `vauchi-core::recovery` and are now
  also consumed by `vauchi-app::ui::recovery_help` (replacing two
  inline literal `>= 20` checks) so the rule has one source of truth
  across core and frontends.

## [0.24.1] — 2026-04-26

### Added

- `MobileDeviceLinkSession` + `DeviceLinkSessionListener` (UniFFI) —
  Phase 1 of the device-link orchestrator
  (`_private/docs/problems/2026-04-25-device-link-orchestrator/`).
  Single core-owned session handle replaces the four per-frontend
  device-link state machines. Cycle thread drives QR-ready emit →
  relay listen → confirmation prompt → user-action wait via
  `mpsc::sync_channel(1)` (capacity 1 = double-tap idempotent) →
  `confirm_link` → `save_device_registry` → response send → terminal
  callbacks. Mirrors G4 Phase 2.5 (`MultiStageSessionListener`,
  `core!668`). Initiator-only Phase 1 — responder-side reserved for a
  follow-up record. The session also closes a pre-existing gap: the
  legacy `MobileDeviceLinkInitiator::confirm_link_with_proof`
  discarded the updated `DeviceRegistry`; the orchestrator persists
  it before posting the response.
- `VauchiPlatform::create_device_link_session_initiator()` —
  production factory for the new session.

### Internal

- `device_link_relay` split into `create_offer` + `poll_for_claim`
  and `claim_and_send_request` + `poll_for_response`. Legacy
  `create_offer_and_listen` / `send_and_receive` become 3-line shims
  with a never-tripped cancel flag. Lets the orchestrator own the
  deadline math (`qr_timestamp + LINK_QR_EXPIRY_SECONDS`) and observe
  cancel on the existing 1 s poll cadence.

### Deprecated

The seven legacy device-link UniFFI items (4 `VauchiPlatform`
methods + 2 wrapper structs) are marked `#[deprecated]`. Frontends
have one binding-republish cycle to migrate before Phase 3 deletes
them:

- `VauchiPlatform::start_device_link`
- `VauchiPlatform::listen_for_device_link_request`
- `VauchiPlatform::send_device_link_response`
- `MobileDeviceLinkInitiator` (struct)
- `VauchiPlatform::start_device_join` (responder, reserved for the
  deferred responder orchestrator)
- `VauchiPlatform::send_device_link_request` (responder, reserved)
- `MobileDeviceLinkResponder` (struct, reserved)

## [0.24.0] — 2026-04-26

### Added

- `VauchiPlatform::contact_detail_footer_action_id(contact_id)` —
  returns `"delete_contact"` (imported) or `"archive_contact"`
  (exchanged), the footer-button id `ContactDetailEngine` would emit.
  Frontends dispatch on the returned id so the view layer stops
  branching on `MobileContact.is_imported` directly. Closes the
  iOS/Android tail of §1A pure-renderer cleanup —
  `_private/docs/problems/2026-04-25-isimported-frontend-cleanup/`.
  Helper also exposed as `vauchi_app::ui::contact_detail_footer_action_id`
  for desktop frontends.
- `mobile_is_valid_pem_certificate(value)` — UniFFI free function
  that returns `true` if the trimmed input begins with
  `-----BEGIN CERTIFICATE-----` and ends with
  `-----END CERTIFICATE-----`. Replaces the per-frontend
  `isValidPem` regex on iOS `SettingsView`. Other PEM labels
  (`PRIVATE KEY`, …) are rejected so the consumer can render a
  "this is not a certificate" hint. Real cryptographic validation
  still happens in the rustls verifier when the cert is consumed by
  `set_pinned_certificate`.

## [0.23.0] — 2026-04-25

### Removed

- Deprecated polling getters on `MobileMultiStageSession`:
  `get_display_qr`, `get_state`, `get_received_data`,
  `get_transport_key`. Use the `MultiStageSessionListener` callbacks
  introduced in 0.22.0 instead. G4 Phase 3 dead-code removal.
- `VauchiPlatform::finalize_multistage_exchange` — listener-path
  persistence (Phase 2.5) makes the explicit finalize call
  unnecessary; the cycle thread persists the contact + ratchet state
  before firing `on_finalized`.

### Fixed

- Listener-path contact persistence regression: cycle thread now
  captures `received_data` + `transport_key` at the Finalized
  transition and runs the `Contact::from_exchange` →
  `save_contact` → `DoubleRatchetState::initialize_initiator` →
  `save_ratchet_state` body before `on_finalized` fires. On
  persistence failure emits `on_state_changed(Failed{reason})` and
  skips `on_finalized`. G4 Phase 2.5.

## [0.22.0] — 2026-04-24

### Added

- `MultiStageSessionListener` UniFFI callback interface plus
  `MobileMultiStageSession::set_listener` / `start` / `cancel` lifecycle —
  core now owns the multi-stage exchange protocol clock via a
  `vauchi-exchange-cycle` thread. Frontends drop their `Timer` /
  `LaunchedEffect` polling loops and render events (`on_qr_payload`,
  `on_state_changed`, `on_finalized(contact_name)`, `on_session_ended`)
  as they arrive. G4 Phase 1 — see
  `_private/docs/problems/2026-04-23-g4-exchange-event-api/`.

### Deprecated

- `MobileMultiStageSession::get_display_qr`, `get_state`,
  `get_received_data`, `get_transport_key` — use the listener callbacks
  instead. Retained through 0.22.x so iOS + Android can migrate in
  sequence; removed in 0.23.

## [0.11.1] — 2026-03-29

### Fixed

- COMBO QR error correction test guard (multistage_e2e_tests)

### Changed

- Minimum Rust version set to 1.93 in workspace manifest
- Added rstest dependency for parameterized social URI tests

## [0.11.0] — 2026-03-28

### Added

- Encrypted exchange APIs for ADR-021 compliance
  (`accept_relay_exchange`, `accept_encrypted_relay_exchange`)
- Hide/unhide contact toggle in ContactDetail screen
- Fingerprint verification engine with verify/unverify API
- Encrypted personal notes (`add_personal_note`, `read_personal_note`)
- Persistent sent delta version tracking (migration v36)
- `prepare_card_update_for_contact()` API for targeted card updates
- `#[non_exhaustive]` on all public enums (future semver safety)
- CABI Windows build + cosign distribution pipeline

### Changed

- COMBO QR error correction raised from M (15%) to Q (25%) for
  better iPhone scan reliability
- Renamed "account" terminology to "identity" across all APIs
  (`scheduleAccountDeletion` → `scheduleIdentityDeletion`, etc.)
- Removed community scoring / field validation APIs (unused)
- Unified card propagation through single crypto path
- Minimum Rust version: 1.93

### Fixed

- Fingerprint verification now clears `has_recovered` flag
- Trust level enforcement for recovery trust assignment
- Blocked contacts rejected in `prepare_card_update_for_contact`
- TOCTOU double lookup eliminated in fingerprint verify screen
- Contact visibility changes persisted on save
- All adversarial-reachable `.unwrap()` calls eliminated

## [0.10.6] — 2026-03-25

Initial versioned release with platform bindings for iOS, macOS,
and Android via vauchi-platform-swift and Maven AAR.
