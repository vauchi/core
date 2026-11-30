<!-- SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

> **Mirror:** This repo is a read-only mirror of [gitlab.com/vauchi/core](https://gitlab.com/vauchi/core). Please open issues and merge requests there.

[![Pipeline](https://img.shields.io/endpoint?url=https://vauchi.gitlab.io/core/badges/pipeline.json&label=pipeline)](https://gitlab.com/vauchi/core)
[![Coverage](https://img.shields.io/endpoint?url=https://vauchi.gitlab.io/core/badges/coverage.json&label=coverage)](https://gitlab.com/vauchi/core)
[![REUSE](https://api.reuse.software/badge/gitlab.com/vauchi/core)](https://api.reuse.software/info/gitlab.com/vauchi/core)

> [!NOTE]
> **You're early — and that's the point.** Vauchi is pre-alpha and
> under heavy development: not yet ready for production, and APIs may
> change without notice. If you're here now, you can help shape it —
> try it, break it, and tell us what's missing.

# Vauchi

Living contact cards you exchange in person — they
keep themselves up to date, for good. No accounts, no
platform in the middle, no one else in the room.

## The Problem

When you exchange contact details with someone, that
information becomes outdated the moment either of you
changes your phone number, email, social media, or
address. You end up with stale contacts, and people
lose touch.

Worse, social media platforms keep users captive by
implicitly threatening them with losing their contacts
if they leave. Your relationships become locked inside
platforms you may no longer want to use.

## The Solution

You exchange a contact card in person — a single,
deliberate moment, like a handshake. From then on the
card stays alive: change your number, your job, your
city, and everyone you've shared it with simply sees
the update. No "my number changed" messages, no company
sitting in the middle of your relationships. The
relationship is yours and theirs — and no one else is
in the room.

## Key Principles

- **In-Person Exchange** - Contact cards are exchanged
  in person (QR code scan, NFC, BLE); a one-off Link
  covers the case when you cannot meet, with weaker
  assurance
- **Selective Sharing** - Control which contacts see
  which fields (work email vs personal)
- **No Messages** - This is not a messenger; it only syncs contact information
- **End-to-End Encrypted** - No server can read your data
- **Decentralized** - Relay servers only pass encrypted
  blobs; the relay is oblivious to content and routes
  mailboxes by rotating tokens, not identities

## Development

### Prerequisites

- Rust 1.78+ (see `rust-toolchain.toml`)
- For mobile: UniFFI, Swift/Xcode (iOS), Kotlin/Gradle (Android)
- For desktop: Node.js, pnpm, Tauri prerequisites

### Commands

```bash
cargo test                        # All tests
cargo test -p vauchi-core         # Core only
cargo clippy -- -D warnings       # Lint
cargo fmt                         # Format
```

### ⚠️ Mandatory Development Rules

**TDD**: Red→Green→Refactor. Test FIRST or delete code and restart.

1. Write failing test (Red)
2. Write minimal code to pass (Green)
3. Refactor
4. Tests trace to `features/*.feature` Gherkin scenarios

**Structure**: `src/` = production code only. `tests/` = tests only. Siblings, not nested.

## Documentation

- **Verify the security claims yourself**: [VERIFY.md](VERIFY.md)
- **Architecture**: [vauchi/docs](https://gitlab.com/vauchi/docs) repository
- **API Reference**: Generated from code comments
- **BDD Scenarios**: `../features/` (separate repo)

## Mobile Development

The `vauchi-platform` crate produces UniFFI bindings consumed by:

- **Android**: Clone [vauchi/android-app](https://gitlab.com/vauchi/android-app), run `./gradlew build`
- **iOS**: Clone [vauchi/ios](https://gitlab.com/vauchi/ios), open in Xcode

See each platform repo for detailed setup instructions.

## Contributing

1. Read [`vauchi/vauchi:README.md`](https://gitlab.com/vauchi/vauchi) for project structure and commit rules
2. Check [vauchi/docs](https://gitlab.com/vauchi/docs) for architecture decisions
3. Follow TDD workflow strictly
4. Ensure `cargo test --workspace` passes before submitting

## Support the Project

Vauchi is open source and community-funded — no VC money, no data harvesting.

- [GitHub Sponsors](https://github.com/sponsors/vauchi)
- [Liberapay](https://liberapay.com/Vauchi/donate)
- [Supporters](https://vauchi.app/docs/about/supporters/) for sponsorship tiers

## License

AGPL-3.0-or-later
