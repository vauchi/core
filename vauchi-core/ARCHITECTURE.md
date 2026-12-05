<!-- SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me> -->
<!-- SPDX-License-Identifier: AGPL-3.0-or-later -->

# Architecture

## Security Model

Vauchi uses established cryptographic protocols to ensure privacy:

- **X25519 key agreement** - Establishes shared secrets during contact
  exchange from keys the two sides pass to each other in that exchange;
  no prekeys are published in advance. Which DH operations depends on
  the mode:
  - QR (`ExchangeSession`), NFC and link mode: one DH of the two
    sides' fresh exchange keys.
  - BLE: two DH operations, the two identity exchange keys with each
    other and the two ephemeral keys with each other.
  - Relay: the two-DH agreement (`TwoDhKeyAgreement` on the side that
    completes; the claiming side computes the same two terms inline),
    the claimer's identity exchange key and a fresh ephemeral key each
    with the key the offer carries, generated fresh for that offer.
- **Double Ratchet** - Provides forward secrecy and break-in
  recovery; each message uses a unique key
- **Ed25519** - Digital signatures for identity verification
- **XChaCha20-Poly1305** - Authenticated encryption for all
  stored and transmitted data

All cryptographic operations use audited RustCrypto crates
(`ed25519-dalek`, `x25519-dalek`, `chacha20poly1305`,
`sha2`, `hmac`, `hkdf`). See
[Cryptography](../../docs/docs/developers/crypto.md)
for full specification.

## Data Flow

```mermaid
flowchart TB
    Alice["Alice<br/>(Device)"]
    Bob["Bob<br/>(Device)"]
    Gateway["OHTTP Gateway<br/>(strips client IP)"]
    RelayA["Relay Server"]
    RelayB["Relay Server"]
    Alice <-- "QR Code<br/>Exchange Keys" --> Bob
    Alice -- "OHTTP encrypted" --> Gateway
    Bob -- "OHTTP encrypted" --> Gateway
    Gateway -- "TLS" --> RelayA
    Gateway -- "TLS" --> RelayB
    RelayA <-- "Store & Fwd" --> RelayB
```

> **Note:** All remote client↔relay traffic flows through an OHTTP
> gateway per ADR-037 — the relay never sees client IP addresses,
> and the gateway never sees request content.

1. **Exchange** - Users scan QR codes to swap their exchange keys
2. **Encrypt** - Card updates are encrypted with Double Ratchet
3. **Relay** - Encrypted blobs pass through oblivious relay servers
4. **Decrypt** - Only the intended recipient can decrypt

## Key Components

### Identity

Each user has a master seed that deterministically derives:

- Ed25519 signing keypair (identity verification)
- X25519 exchange keypair (key agreement)

### Contact Cards

Structured data with typed fields (email, phone, etc.) and:

- Per-field visibility rules
- Delta-based sync (only changes transmitted)
- Signature verification

### Sync Protocol

- Offline-first with queue-based delivery
- Automatic retry with exponential backoff
- Acknowledgment tracking
- Update coalescing to reduce bandwidth

### Transport Layer

- Abstract `Transport` trait for platform implementations
- Connection management with auto-reconnect
- Message framing and versioning
