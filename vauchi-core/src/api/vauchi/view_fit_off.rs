// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! A build without the cohort update path has no update limit to keep
//! (`view_fit.rs`, vauchi/private#1618).

use super::ProfileEngine;
use crate::api::VauchiResult;
use crate::card::ContactCard;
use crate::sync::SyncItem;

pub(super) struct ViewSizes;

impl ProfileEngine {
    pub(super) fn view_sizes(&self, _own_card: Option<&ContactCard>) -> VauchiResult<ViewSizes> {
        Ok(ViewSizes)
    }

    pub(super) fn views_still_fit(
        &self,
        _before: &ViewSizes,
        _own_card: Option<&ContactCard>,
    ) -> VauchiResult<()> {
        Ok(())
    }

    pub(super) fn with_travelling_picture(
        &self,
        _card: &ContactCard,
    ) -> VauchiResult<Option<ContactCard>> {
        Ok(None)
    }

    pub(super) fn travelling_group_picture(&self, raw: &[u8]) -> VauchiResult<Vec<u8>> {
        crate::card::normalize_avatar(raw).map_err(|e| {
            crate::api::VauchiError::InvalidState(
                crate::contact::labels::GroupError::InvalidAvatar(e.to_string()).to_string(),
            )
        })
    }

    pub(super) fn fitting<T>(&self, write: impl FnOnce() -> VauchiResult<T>) -> VauchiResult<T> {
        write()
    }

    pub(super) fn run_fitting<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Option<SyncItem>)>,
    ) -> VauchiResult<T> {
        self.run_with_staged_sync(op)
    }

    pub(super) fn run_fitting_many<T>(
        &self,
        op: impl FnOnce() -> VauchiResult<(T, Vec<SyncItem>)>,
    ) -> VauchiResult<T> {
        self.run_with_staged_sync_many(op)
    }
}
