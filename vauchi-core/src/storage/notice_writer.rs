// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Excludes competing sync writers without holding a database transaction.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::path::Path;

use super::{Storage, StorageError};

// INLINE_TEST_REQUIRED: exercise the crate-private sync writer guard, including a real child process.
#[cfg(test)]
#[path = "notice_writer_tests.rs"]
mod tests;

pub(crate) struct NoticeWriter<'a> {
    held: &'a Cell<bool>,
    _file: Option<File>,
}

impl Drop for NoticeWriter<'_> {
    fn drop(&mut self) {
        self.held.set(false);
    }
}

impl<'a> NoticeWriter<'a> {
    pub(super) fn acquire(
        held: &'a Cell<bool>,
        path: Option<&Path>,
    ) -> Result<Option<Self>, StorageError> {
        if held.get() {
            return Ok(None);
        }
        let file = path.map(open_writer_file).transpose()?;
        if let Some(file) = &file
            && !try_lock_exclusive(file)?
        {
            return Ok(None);
        }
        held.set(true);
        Ok(Some(Self { held, _file: file }))
    }
}

impl Storage {
    /// Retain this guard across durable preparation, all network attempts and
    /// receipt commits. Busy callers defer; dropping or exiting releases it.
    pub(crate) fn try_notice_writer(&self) -> Result<Option<NoticeWriter<'_>>, StorageError> {
        self.ensure_seal_usable()?;
        if self.notice_writer_path.is_none()
            && (self.db_path.is_some() || self.seal_target.is_some())
        {
            return Err(unavailable());
        }
        NoticeWriter::acquire(&self.notice_writer_held, self.notice_writer_path.as_deref())
    }
}

fn open_writer_file(path: &Path) -> Result<File, StorageError> {
    let canonical = path.canonicalize().map_err(|_| unavailable())?;
    let mut name = canonical.into_os_string();
    name.push(".notice-writer");
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // WHY: never unlink the sidecar; another opener must lock the same inode (private#1375).
    options.open(name).map_err(|_| unavailable())
}

// WHY: std's File::try_lock answers Unsupported on Android; flock is the same
// lock std takes on Linux and Apple (vauchi/private#1626).
#[cfg(unix)]
fn try_lock_exclusive(file: &File) -> Result<bool, StorageError> {
    use rustix::fs::{FlockOperation, flock};
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(error) if error == rustix::io::Errno::WOULDBLOCK => Ok(false),
        Err(_) => Err(unavailable()),
    }
}

#[cfg(not(unix))]
#[expect(
    clippy::disallowed_methods,
    reason = "std locks files on Windows; every unix target takes flock above"
)]
fn try_lock_exclusive(file: &File) -> Result<bool, StorageError> {
    match file.try_lock() {
        Ok(()) => Ok(true),
        Err(std::fs::TryLockError::WouldBlock) => Ok(false),
        Err(std::fs::TryLockError::Error(_)) => Err(unavailable()),
    }
}

fn unavailable() -> StorageError {
    StorageError::InvalidData("notice writer unavailable".into())
}
