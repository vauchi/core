// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use cucumber::{then, when};

use crate::VauchiWorld;
use vauchi_core_testkit::scenarios::ble_payload::BlePayloadScenario;

fn payload(world: &VauchiWorld) -> &BlePayloadScenario {
    world
        .ble_payload
        .as_ref()
        .expect("Alice generated a BLE payload")
}

#[then("the payload should contain Alice's identity key")]
fn identity_key(world: &mut VauchiWorld) {
    payload(world).assert_identity_key(
        world
            .party("Alice")
            .identity()
            .expect("Alice has an identity"),
    );
}

#[then("the payload should contain a fresh ephemeral X25519 exchange key")]
fn exchange_key(world: &mut VauchiWorld) {
    payload(world).assert_exchange_key();
    payload(world).assert_ephemeral_differs(
        world
            .party("Alice")
            .identity()
            .expect("Alice has an identity"),
    );
}

#[when("the payload is serialized and deserialized")]
fn roundtrip(world: &mut VauchiWorld) {
    world
        .ble_payload
        .as_mut()
        .expect("Alice generated a BLE payload")
        .serialize_and_deserialize();
}

#[then("all fields should be preserved exactly")]
fn fields_preserved(world: &mut VauchiWorld) {
    payload(world).assert_roundtrip();
}

#[then("the payload should have a valid Ed25519 signature")]
fn signature(world: &mut VauchiWorld) {
    payload(world).assert_signature();
}

#[then("verifying the signature with Alice's identity key should succeed")]
fn alice_signature(world: &mut VauchiWorld) {
    payload(world).assert_identity_key(
        world
            .party("Alice")
            .identity()
            .expect("Alice has an identity"),
    );
    payload(world).assert_signature();
}

#[then("the serialized payload should be exactly 174 bytes")]
fn size(world: &mut VauchiWorld) {
    payload(world).assert_size();
}

#[then("the ephemeral exchange key should differ from Alice's identity key")]
fn ephemeral_differs(world: &mut VauchiWorld) {
    payload(world).assert_ephemeral_differs(
        world
            .party("Alice")
            .identity()
            .expect("Alice has an identity"),
    );
}
