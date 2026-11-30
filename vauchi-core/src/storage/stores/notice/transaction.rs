// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

impl NoticeStore<'_> {
    pub(crate) fn with_notice_transaction<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        if let Some(storage) = self.storage {
            return storage.with_notice_transaction(operation);
        }
        if !self.conn.is_autocommit() {
            return Err(StorageError::InvalidData(
                "notice save requires its own transaction".into(),
            )
            .into());
        }
        let _durable = crate::storage::full_sync::FullSync::full(self.conn).map_err(E::from)?;
        let transaction = rusqlite::Transaction::new_unchecked(
            self.conn,
            rusqlite::TransactionBehavior::Immediate,
        )
        .map_err(StorageError::from)
        .map_err(E::from)?;
        let value = operation()?;
        transaction
            .commit()
            .map_err(StorageError::from)
            .map_err(E::from)?;
        Ok(value)
    }
}
