// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

use super::*;

pub(in crate::storage::stores) fn with_notice_transaction<T, E>(
    storage: Option<&Storage>,
    conn: &Connection,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E>
where
    E: From<StorageError>,
{
    if let Some(storage) = storage {
        return storage.with_notice_transaction(operation);
    }
    if !conn.is_autocommit() {
        return Err(
            StorageError::InvalidData("notice save requires its own transaction".into()).into(),
        );
    }
    let _durable = crate::storage::full_sync::FullSync::full(conn).map_err(E::from)?;
    let transaction =
        rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
            .map_err(StorageError::from)
            .map_err(E::from)?;
    let value = operation()?;
    if let Err(err) = transaction.commit() {
        if !conn.is_autocommit()
            && let Err(rollback) = conn.execute_batch("ROLLBACK")
        {
            tracing::warn!(
                target: "vauchi.storage.notice",
                error = %rollback,
                "rollback failed after commit error"
            );
        }
        return Err(StorageError::from(err).into());
    }
    Ok(value)
}

impl NoticeStore<'_> {
    pub(crate) fn with_notice_transaction<T, E>(
        &self,
        operation: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E>
    where
        E: From<StorageError>,
    {
        with_notice_transaction(self.storage, self.conn, operation)
    }
}
