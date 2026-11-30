// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use crate::VauchiWorld;
use vauchi_core_testkit::scenarios::duress::{self, DuressSession};

fn install_profile(world: &mut VauchiWorld, session: DuressSession) {
    world.vauchi = session.vauchi;
    world.engine = None;
    world.contacts.clear();
    world.contacts.insert("Bob".into(), session.real_contact_id);
}

pub fn configure(world: &mut VauchiWorld) {
    install_profile(world, duress::configured_profile());
}

pub fn enter(world: &mut VauchiWorld) {
    install_profile(world, duress::duress_session());
}
