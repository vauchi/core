// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::VauchiWorld;
use vauchi_core_testkit::scenarios::duress;

/// Configures duress on the identity the scenario already has; earlier
/// steps' contacts and card stay.
pub fn configure(world: &mut VauchiWorld) {
    duress::configure(&mut world.vauchi);
}

pub fn enter(world: &mut VauchiWorld) {
    configure(world);
    duress::unlock(&mut world.vauchi);
}
