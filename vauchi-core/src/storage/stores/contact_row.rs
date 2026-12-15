// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Contact domain persistence view — row mappers (impl ContactStore).

use crate::crypto::SymmetricKey;

use super::super::StorageError;
use super::ContactStore;
use crate::card::ContactCard;
use crate::contact::Contact;
use crate::contact::ImportSource;
use crate::crypto::cek::ContentEncryptionKey;
use crate::exchange::TrustMetrics;
use crate::exchange::reciprocity::{ConfirmationChannel, Reciprocity};
use crate::exchange_types::ExchangeTransport;

/// Columns `ContactRow::from_row` reads, for every contact SELECT.
pub(super) const CONTACT_COLUMNS: &str = "id, public_key, card_encrypted, shared_key_encrypted, visibility_rules_encrypted, exchange_timestamp, fingerprint_verified, blocked, hidden, favorite, recovery_trusted, proposal_trusted, cek_encrypted, exchange_transport, has_recovered, card_updated_at, relay_url_encrypted, trust_metrics, contact_kind, import_source, imported_at, original_uid_encrypted, deleted_at, archived, archived_at, ignored, ignored_at, reciprocity, confirmation_channel, save_to_address_book";

/// Internal struct for database row data.
#[allow(dead_code)] // Fields are used via destructuring in row_to_contact
pub(super) struct ContactRow {
    pub id: String,
    pub public_key: Vec<u8>,
    pub card_encrypted: Vec<u8>,
    pub shared_key_encrypted: Vec<u8>,
    pub visibility_rules_encrypted: Option<Vec<u8>>,
    pub exchange_timestamp: i64,
    pub fingerprint_verified: i32,
    pub blocked: i32,
    pub hidden: i32,
    pub favorite: i32,
    pub recovery_trusted: i32,
    pub proposal_trusted: i32,
    pub cek_encrypted: Option<Vec<u8>>,
    pub exchange_transport: String,
    pub has_recovered: i32,
    pub card_updated_at: Option<i64>,
    pub relay_url_encrypted: Option<Vec<u8>>,
    pub trust_metrics: Option<String>,
    pub contact_kind: String,
    pub import_source: Option<String>,
    pub imported_at: Option<i64>,
    pub original_uid_encrypted: Option<Vec<u8>>,
    pub original_uid_hmac: Option<Vec<u8>>,
    pub deleted_at: Option<i64>,
    pub archived: i32,
    pub archived_at: Option<i64>,
    pub ignored: i32,
    pub ignored_at: Option<i64>,
    pub reciprocity: Option<String>,
    pub confirmation_channel: Option<String>,
    pub save_to_address_book: i32,
}

impl ContactRow {
    pub(super) fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get("id")?,
            public_key: row.get("public_key")?,
            card_encrypted: row.get("card_encrypted")?,
            shared_key_encrypted: row.get("shared_key_encrypted")?,
            visibility_rules_encrypted: row.get("visibility_rules_encrypted")?,
            exchange_timestamp: row.get("exchange_timestamp")?,
            fingerprint_verified: row.get("fingerprint_verified")?,
            blocked: row.get("blocked")?,
            hidden: row.get("hidden")?,
            favorite: row.get("favorite")?,
            recovery_trusted: row.get("recovery_trusted")?,
            proposal_trusted: row.get("proposal_trusted")?,
            cek_encrypted: row.get("cek_encrypted")?,
            exchange_transport: row.get("exchange_transport")?,
            has_recovered: row.get("has_recovered")?,
            card_updated_at: row.get("card_updated_at")?,
            relay_url_encrypted: row.get("relay_url_encrypted")?,
            trust_metrics: row.get("trust_metrics")?,
            contact_kind: row.get("contact_kind")?,
            import_source: row.get("import_source")?,
            imported_at: row.get("imported_at")?,
            original_uid_encrypted: row.get("original_uid_encrypted")?,
            original_uid_hmac: None,
            deleted_at: row.get("deleted_at")?,
            archived: row.get("archived")?,
            archived_at: row.get("archived_at")?,
            ignored: row.get("ignored")?,
            ignored_at: row.get("ignored_at")?,
            reciprocity: row.get("reciprocity")?,
            confirmation_channel: row.get("confirmation_channel")?,
            save_to_address_book: row.get("save_to_address_book")?,
        })
    }
}

impl ContactStore<'_> {
    /// Encrypt a contact into a `ContactRow` ready for the database.
    ///
    /// Handles CEK vs storage-key encryption, shared key encryption,
    /// visibility rules serialization, and all contact-kind-specific
    /// field mapping. Replaces the 15-element tuple from C11.
    pub(super) fn contact_to_row(&self, contact: &Contact) -> Result<ContactRow, StorageError> {
        let card_json = serde_json::to_vec(contact.card())
            .map_err(|e| StorageError::Serialization(e.to_string()))?;

        let (card_encrypted, cek_encrypted) = if let Some(cek) = contact.cek() {
            let card_ct = cek
                .encrypt(&card_json)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let cek_ct = crate::crypto::encrypt(self.key, &cek.to_bytes())
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            (card_ct, Some(cek_ct))
        } else {
            let card_ct = crate::crypto::encrypt(self.key, &card_json)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            (card_ct, None)
        };

        // Build kind-specific fields
        let (
            public_key,
            shared_key_encrypted,
            visibility_rules_encrypted,
            exchange_timestamp,
            fingerprint_verified,
            recovery_trusted,
            proposal_trusted,
            exchange_transport,
            has_recovered,
            relay_url_encrypted,
            trust_metrics,
            contact_kind,
            import_source,
            imported_at,
            original_uid,
        ) = if let Some(ex) = contact.kind().exchanged_data() {
            let sk_encrypted = crate::crypto::encrypt(self.key, ex.shared_key.as_bytes())
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let vis_json = serde_json::to_string(&ex.visibility_rules)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            let vis_encrypted = crate::crypto::encrypt(self.key, vis_json.as_bytes())
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let transport = serde_json::to_value(ex.exchange_transport)
                .map_err(|e| StorageError::Serialization(e.to_string()))?
                .as_str()
                .unwrap_or("Qr")
                .to_string();
            let relay_encrypted = ex
                .relay_url
                .as_deref()
                .map(|url| {
                    crate::crypto::encrypt(self.key, url.as_bytes())
                        .map_err(|e| StorageError::Encryption(e.to_string()))
                })
                .transpose()?;
            let tm_json = ex
                .trust_metrics
                .as_ref()
                .map(|m| {
                    serde_json::to_string(m).map_err(|e| StorageError::Serialization(e.to_string()))
                })
                .transpose()?;

            (
                ex.public_key.to_vec(),
                sk_encrypted,
                Some(vis_encrypted),
                ex.exchange_timestamp as i64,
                ex.fingerprint_verified as i32,
                ex.recovery_trusted as i32,
                ex.proposal_trusted as i32,
                transport,
                ex.has_recovered as i32,
                relay_encrypted,
                tm_json,
                "exchanged".to_string(),
                None,
                None,
                None,
            )
        } else if let Some(imp) = contact.kind().imported_data() {
            let uid = imp.original_uid.as_deref();
            let uid_encrypted = uid
                .map(|uid| {
                    crate::crypto::encrypt(self.key, uid.as_bytes())
                        .map_err(|e| StorageError::Encryption(e.to_string()))
                })
                .transpose()?;
            let source_str = serde_json::to_string(&imp.source)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;

            (
                vec![],
                vec![],
                None,
                0i64,
                0i32,
                0i32,
                0i32,
                String::new(),
                0i32,
                None,
                None,
                "imported".to_string(),
                Some(source_str),
                Some(imp.imported_at as i64),
                uid_encrypted,
            )
        } else {
            return Err(StorageError::Serialization("Unknown contact kind".into()));
        };

        // Serialize reciprocity fields
        let reciprocity = contact.kind().exchanged_data().and_then(|ex| {
            ex.reciprocity.map(|r| {
                serde_json::to_value(r)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default()
            })
        });
        let confirmation_channel = contact.kind().exchanged_data().and_then(|ex| {
            ex.confirmation_channel.map(|c| {
                serde_json::to_value(c)
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default()
            })
        });

        Ok(ContactRow {
            id: contact.id().to_string(),
            public_key,
            card_encrypted,
            shared_key_encrypted,
            visibility_rules_encrypted,
            exchange_timestamp,
            fingerprint_verified,
            blocked: contact.is_blocked() as i32,
            hidden: contact.is_hidden() as i32,
            favorite: contact.is_favorite() as i32,
            recovery_trusted,
            proposal_trusted,
            cek_encrypted,
            exchange_transport,
            has_recovered,
            card_updated_at: contact.card_updated_at().map(|t| t as i64),
            relay_url_encrypted,
            trust_metrics,
            contact_kind,
            import_source,
            imported_at,
            original_uid_encrypted: original_uid,
            original_uid_hmac: contact
                .kind()
                .imported_data()
                .and_then(|imp| imp.original_uid.as_deref())
                .map(|uid| {
                    crate::storage::lookup::lookup_hmac(
                        self.key,
                        crate::storage::lookup::CONTACT_UID_LOOKUP_DOMAIN,
                        uid.as_bytes(),
                    )
                }),
            deleted_at: contact.deleted_at().map(|t| t as i64),
            archived: contact.is_archived() as i32,
            archived_at: contact.archived_at().map(|t| t as i64),
            ignored: contact.is_ignored() as i32,
            ignored_at: contact.ignored_at().map(|t| t as i64),
            reciprocity,
            confirmation_channel,
            save_to_address_book: contact.is_save_to_address_book() as i32,
        })
    }

    /// Converts a database row to a Contact.
    ///
    /// CEK-aware: if `cek_encrypted` is present, decrypts the CEK with the
    /// storage key, then decrypts the card with the CEK. Otherwise, decrypts
    /// the card with the storage key (legacy path).
    pub(super) fn row_to_contact(&self, row: ContactRow) -> Result<Contact, StorageError> {
        let (card, cek) = if let Some(ref cek_encrypted) = row.cek_encrypted {
            let cek_bytes = crate::crypto::decrypt(self.key, cek_encrypted)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let cek_array: [u8; 32] = cek_bytes
                .try_into()
                .map_err(|_| StorageError::Encryption("Invalid CEK length".into()))?;
            let cek = ContentEncryptionKey::from_bytes(cek_array);

            let card_json = cek
                .decrypt(&row.card_encrypted)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let mut card: ContactCard = serde_json::from_slice(&card_json)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            card.resolve_stored_network_ids();
            (card, Some(cek))
        } else {
            let card_json = crate::crypto::decrypt(self.key, &row.card_encrypted)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let mut card: ContactCard = serde_json::from_slice(&card_json)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            card.resolve_stored_network_ids();
            (card, None)
        };

        if row.contact_kind == "imported" {
            return self.row_to_imported_contact(row, card, cek);
        }

        // === Exchanged contact path (default, backward-compatible) ===
        self.row_to_exchanged_contact(row, card, cek)
    }

    /// Reconstructs an imported contact from a database row.
    fn row_to_imported_contact(
        &self,
        row: ContactRow,
        card: ContactCard,
        cek: Option<ContentEncryptionKey>,
    ) -> Result<Contact, StorageError> {
        let source: ImportSource = row
            .import_source
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| StorageError::Serialization(e.to_string()))?
            .unwrap_or(ImportSource::Manual);

        let imported_at = row.imported_at.unwrap_or(0) as u64;

        let original_uid = row
            .original_uid_encrypted
            .map(|ciphertext| {
                let plain = crate::crypto::decrypt(self.key, &ciphertext)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                String::from_utf8(plain).map_err(|e| StorageError::Serialization(e.to_string()))
            })
            .transpose()?;
        let mut contact =
            Contact::from_import_stored(row.id, card, source, imported_at, original_uid);

        if row.blocked != 0 {
            contact.set_blocked(true);
        }
        if row.hidden != 0 {
            contact.set_hidden(true);
        }
        if row.favorite != 0 {
            contact.set_favorite(true);
        }
        if row.save_to_address_book != 0 {
            contact.set_save_to_address_book(true);
        }
        contact.set_card_updated_at(row.card_updated_at.map(|t| t as u64));

        if let Some(ts) = row.deleted_at {
            contact.soft_delete(ts as u64);
        }
        if row.archived != 0 {
            if let Some(ts) = row.archived_at {
                contact.archive(ts as u64);
            } else {
                contact.archive(0);
            }
        }
        if row.ignored != 0 {
            contact.ignore(row.ignored_at.unwrap_or(0) as u64);
        }

        if let Some(cek) = cek {
            contact.set_cek(cek);
        }

        Ok(contact)
    }

    /// Reconstructs an exchanged contact from a database row.
    fn row_to_exchanged_contact(
        &self,
        row: ContactRow,
        card: ContactCard,
        cek: Option<ContentEncryptionKey>,
    ) -> Result<Contact, StorageError> {
        let shared_key_bytes = crate::crypto::decrypt(self.key, &row.shared_key_encrypted)
            .map_err(|e| StorageError::Encryption(e.to_string()))?;
        let shared_key_array: [u8; 32] = shared_key_bytes
            .try_into()
            .map_err(|_| StorageError::Encryption("Invalid key length".into()))?;
        let shared_key = SymmetricKey::from_bytes_unchecked(shared_key_array);

        // Parse public key — HR-2: empty blob from imported contact fails safely here
        let public_key: [u8; 32] = row
            .public_key
            .try_into()
            .map_err(|_| StorageError::Encryption("Invalid public key length".into()))?;

        let visibility_rules = if let Some(encrypted) = row.visibility_rules_encrypted {
            let json_bytes = crate::crypto::decrypt(self.key, &encrypted)
                .map_err(|e| StorageError::Encryption(e.to_string()))?;
            let json = String::from_utf8(json_bytes)
                .map_err(|e| StorageError::Serialization(e.to_string()))?;
            serde_json::from_str(&json).map_err(|e| StorageError::Serialization(e.to_string()))?
        } else {
            crate::contact::VisibilityRules::new()
        };

        let mut contact = Contact::from_sync_data_full(
            public_key,
            card,
            shared_key,
            row.exchange_timestamp as u64,
            row.fingerprint_verified != 0,
            visibility_rules,
            row.hidden != 0,
            row.blocked != 0,
            row.recovery_trusted != 0,
        );

        if row.favorite != 0 {
            contact.set_favorite(true);
        }
        if row.save_to_address_book != 0 {
            contact.set_save_to_address_book(true);
        }

        // Restore proposal_trusted flag from storage. best-effort: if
        // the contact's trust level has drifted (e.g. now blocked since
        // save), set() returns Err and the flag falls back to default
        if row.proposal_trusted != 0 {
            #[allow(clippy::let_underscore_must_use)]
            let _ = contact.set_proposal_trusted(true);
        }

        if let Some(cek) = cek {
            contact.set_cek(cek);
        }

        // Restore trust metric fields from storage.
        //
        // Site 8 of `2026-05-21-silent-failures-in-security-paths`:
        // `exchange_transport` is the ADR-034 trust-derivation input. A
        // corrupt or downgraded column used to fall back to `Default`
        // (`Qr`) via `unwrap_or_default()`, silently producing a wrong
        // trust badge. Propagate the deserialization error as
        // `StorageError::Serialization` so the contact load fails loudly
        // — that's the only honest signal for an ADR-034 input we
        // couldn't parse.
        let transport: ExchangeTransport =
            serde_json::from_value(serde_json::Value::String(row.exchange_transport.clone()))
                .map_err(|e| {
                    StorageError::Serialization(format!(
                        "row_to_contact: exchange_transport column unparsable ({e}); ADR-034 \
                 trust-derivation input must round-trip — raw value: {raw:?}",
                        raw = row.exchange_transport
                    ))
                })?;
        contact.set_exchange_transport(transport);
        contact.set_has_recovered(row.has_recovered != 0);
        contact.set_card_updated_at(row.card_updated_at.map(|t| t as u64));

        let relay_url = row
            .relay_url_encrypted
            .map(|ciphertext| {
                let plain = crate::crypto::decrypt(self.key, &ciphertext)
                    .map_err(|e| StorageError::Encryption(e.to_string()))?;
                String::from_utf8(plain).map_err(|e| StorageError::Serialization(e.to_string()))
            })
            .transpose()?;
        contact.set_relay_url(relay_url);

        // Restore trust metrics from storage (JSON column, NULL for legacy contacts).
        //
        // Site 8 peer: enrichment field — a corrupt row should still let
        // the contact load (so the user sees their name + can re-exchange
        // to repair) but the failure must not be silent. Surface via
        // tracing::debug! and fall back to None.
        let trust_metrics: Option<TrustMetrics> =
            row.trust_metrics
                .and_then(|s| match serde_json::from_str(&s) {
                    Ok(m) => Some(m),
                    Err(e) => {
                        // Non-fatal enrichment load: a corrupt trust_metrics row
                        // should not prevent the contact from loading. Log at
                        // debug level — the caller decides whether to surface.
                        tracing::debug!(
                            target: "vauchi.storage.contact_row",
                            contact_id = %row.id,
                            error = %e,
                            "trust_metrics column unparsable; falling back to None"
                        );
                        None
                    }
                });
        contact.set_trust_metrics(trust_metrics);

        // Restore reciprocity from storage (TEXT column, NULL for legacy contacts).
        // Site 8 peer: same shape — log + fallback.
        if let Some(r) = row.reciprocity.and_then(|s| {
            match serde_json::from_value::<Reciprocity>(serde_json::Value::String(s)) {
                Ok(r) => Some(r),
                Err(e) => {
                    // Non-fatal enrichment load: a corrupt reciprocity row
                    // should not prevent the contact from loading. Log at
                    // debug level — the caller decides whether to surface.
                    tracing::debug!(
                        target: "vauchi.storage.contact_row",
                        contact_id = %row.id,
                        error = %e,
                        "reciprocity column unparsable; leaving contact reciprocity un-set"
                    );
                    None
                }
            }
        }) {
            contact.set_reciprocity(r);
        }
        // Site 8 peer: same shape — log + fallback.
        if let Some(c) = row.confirmation_channel.and_then(|s| {
            match serde_json::from_value::<ConfirmationChannel>(serde_json::Value::String(s)) {
                Ok(c) => Some(c),
                Err(e) => {
                    // Non-fatal enrichment load: a corrupt confirmation_channel row
                    // should not prevent the contact from loading. Log at
                    // debug level — the caller decides whether to surface.
                    tracing::debug!(
                        target: "vauchi.storage.contact_row",
                        contact_id = %row.id,
                        error = %e,
                        "confirmation_channel column unparsable; leaving un-set"
                    );
                    None
                }
            }
        }) {
            contact.set_confirmation_channel(c);
        }

        if let Some(ts) = row.deleted_at {
            contact.soft_delete(ts as u64);
        }
        if row.archived != 0 {
            if let Some(ts) = row.archived_at {
                contact.archive(ts as u64);
            } else {
                contact.archive(0);
            }
        }
        if row.ignored != 0 {
            contact.ignore(row.ignored_at.unwrap_or(0) as u64);
        }

        Ok(contact)
    }
}
