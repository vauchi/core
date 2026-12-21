// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use std::collections::VecDeque;

use zeroize::Zeroizing;

use super::{CompletedGenesis, GenesisAssembly, GenesisRecordError};
use crate::notice::saved::{self, Kind};

const RETENTION_SECONDS: u64 = 21 * 86_400;
const MAX_ASSEMBLIES: usize = 32;
const MAX_COMPLETED: usize = 32;

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct GenesisPending {
    assemblies: Vec<(u64, GenesisAssembly)>,
    completed: VecDeque<[u8; 7]>,
}

impl GenesisPending {
    pub fn add(
        &mut self,
        routing_key: &[u8; 32],
        record: &[u8],
        now: u64,
    ) -> Result<Option<CompletedGenesis>, GenesisRecordError> {
        self.expire(now);
        let week = crate::notice::direction::week(now);
        if !super::record::has_marker(routing_key, week, record) {
            return Ok(None);
        }
        let Some(chunk) = super::record::open(routing_key, week, record) else {
            return Ok(None);
        };
        if self.completed.contains(&chunk.operation) {
            return Ok(None);
        }
        let position = self
            .assemblies
            .iter()
            .position(|(_, assembly)| assembly.operation() == chunk.operation);
        let index = match position {
            Some(index) => index,
            None => {
                if self.assemblies.len() >= MAX_ASSEMBLIES {
                    self.assemblies.remove(0);
                }
                self.assemblies
                    .push((now, GenesisAssembly::new(chunk.operation)));
                self.assemblies.len() - 1
            }
        };
        let completed = self.assemblies[index].1.add_at(routing_key, week, record)?;
        let Some(completed) = completed else {
            return Ok(None);
        };
        self.assemblies.remove(index);
        if self.completed.len() >= MAX_COMPLETED {
            self.completed.pop_front();
        }
        self.completed.push_back(chunk.operation);
        Ok(Some(completed))
    }

    pub fn is_empty(&self) -> bool {
        self.assemblies.is_empty() && self.completed.is_empty()
    }

    pub fn save(&self) -> Result<Zeroizing<Vec<u8>>, saved::SavedError> {
        saved::save(Kind::GenesisPending, self)
    }

    pub fn load(bytes: &[u8], now: u64) -> Result<Self, saved::SavedError> {
        let mut pending: Self = saved::load(Kind::GenesisPending, bytes)?;
        pending.expire(now);
        Ok(pending)
    }

    fn expire(&mut self, now: u64) {
        self.assemblies.retain_mut(|(noted_at, _)| {
            if *noted_at > now {
                *noted_at = now;
            }
            now - *noted_at < RETENTION_SECONDS
        });
    }
}
