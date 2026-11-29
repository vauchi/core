// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The slow-link density contract also applies to cards with bootstrap metadata.

use vauchi_core::exchange::multistage::qr_codec::{StageQr, parse_qr};
use vauchi_core::exchange::multistage::session::MultiStageSession;
use vauchi_core::exchange::multistage::types::ProtocolState;

// @internal
#[test]
fn slow_link_data_frames_fit_version_five_with_bootstrap_sized_cards() {
    let (alice, bob) = exchange_with_slow_frames(1768, 1360);
    assert_eq!(alice.get_received_data(), Some(vec![0xB2; 1360]));
    assert_eq!(bob.get_received_data(), Some(vec![0xA1; 1768]));
}

// @internal
#[test]
fn slow_link_frames_keep_their_density_for_avatar_and_maximum_card_sizes() {
    for sizes in [(8192, 1768), (65536 + 8192 + 165, 0)] {
        let (alice, bob) = exchange_with_slow_frames(sizes.0, sizes.1);
        assert_eq!(alice.get_received_data(), Some(vec![0xB2; sizes.1]));
        assert_eq!(bob.get_received_data(), Some(vec![0xA1; sizes.0]));
    }
}

fn exchange_with_slow_frames(
    alice_size: usize,
    bob_size: usize,
) -> (MultiStageSession, MultiStageSession) {
    let mut alice = MultiStageSession::new(vec![0xA1; alice_size]);
    let mut bob = MultiStageSession::new(vec![0xB2; bob_size]);

    for _ in 0..10000 {
        let aq = alice.get_display_qr();
        let bq = bob.get_display_qr();
        for frame in [&aq, &bq].into_iter().flatten() {
            if let StageQr::Data { ack_bitmap, .. } = parse_qr(&frame.data).unwrap() {
                let code =
                    qrcode::QrCode::with_error_correction_level(&frame.data, qrcode::EcLevel::L)
                        .unwrap();
                assert!(
                    code.width() <= 37,
                    "slow-link frame grew to {} modules: {} characters, {} ACK bytes",
                    code.width(),
                    frame.data.len(),
                    ack_bitmap.len(),
                );
            }
        }
        if let Some(frame) = aq {
            bob.process_scanned_qr(&frame.data);
        }
        if let Some(frame) = bq {
            alice.process_scanned_qr(&frame.data);
        }
        if alice.get_state() == ProtocolState::Finalized
            && bob.get_state() == ProtocolState::Finalized
        {
            break;
        }
    }

    assert_eq!(alice.get_state(), ProtocolState::Finalized);
    assert_eq!(bob.get_state(), ProtocolState::Finalized);
    (alice, bob)
}
