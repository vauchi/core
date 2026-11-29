// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Asymmetric transfers must advertise every page even while revealing.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use vauchi_core::exchange::multistage::link_trainer::STEP_UP_TO_V7_READS;
use vauchi_core::exchange::multistage::qr_codec::{StageQr, parse_qr, with_header};
use vauchi_core::exchange::multistage::session::MultiStageSession;
use vauchi_core::exchange::multistage::training_header::TrainingHeader;
use vauchi_core::exchange::multistage::types::ProtocolState;
use vauchi_core::monotonic::FakeMonotonicClock;

// @internal
#[test]
fn a_one_chunk_sender_acknowledges_every_page_during_reveal() {
    for large_size in [1768, 2048, 8192] {
        let clock = Arc::new(FakeMonotonicClock::new());
        let mut small = MultiStageSession::new(Vec::new()).with_monotonic(clock.clone());
        let mut large =
            MultiStageSession::new(vec![0xA1; large_size]).with_monotonic(clock.clone());
        let small_init = small.get_display_qr().unwrap();
        let large_init = large.get_display_qr().unwrap();
        let fast_echo = TrainingHeader::new(0, &[], STEP_UP_TO_V7_READS).unwrap();
        small.process_scanned_qr(&with_header(&large_init.data, &fast_echo).unwrap());
        large.process_scanned_qr(&small_init.data);
        let first = (0..100)
            .filter_map(|_| small.get_display_qr())
            .find(|frame| matches!(parse_qr(&frame.data), Ok(StageQr::Data { .. })))
            .expect("DATA is interleaved with rescue advertisements");
        assert!(matches!(
            parse_qr(&first.data).unwrap(),
            StageQr::Data { chunk_total: 1, .. }
        ));
        large.process_scanned_qr(&first.data);

        let mut total = 0u16;
        let mut pages_during_reveal = BTreeSet::new();
        let mut ack_channel_completed = false;
        let mut dropped_higher_page = false;
        let mut older_data = None;
        for _ in 0..3000 {
            let revealing = matches!(
                small.get_state(),
                ProtocolState::Verifying
                    | ProtocolState::Confirming
                    | ProtocolState::Complete
                    | ProtocolState::Finalized
            );
            if let Some(frame) = small.get_display_qr()
                && revealing
            {
                if let StageQr::Data { ack_bitmap, .. } = parse_qr(&frame.data).unwrap() {
                    let page: [u8; 3] = ack_bitmap.try_into().unwrap();
                    let page_index = u16::from_le_bytes([page[0], page[1]]);
                    if page_index == 3 && !dropped_higher_page {
                        dropped_higher_page = true;
                    } else {
                        if page_index == 3 && !pages_during_reveal.contains(&3) {
                            assert!(matches!(large.get_state(), ProtocolState::Transferring {
                                chunks_sent, chunks_total, ..
                            } if chunks_sent < chunks_total));
                        }
                        pages_during_reveal.insert(page_index);
                        large.process_scanned_qr(&frame.data);
                        if let Some(older) = older_data.as_deref() {
                            large.process_scanned_qr(older);
                        }
                        older_data = Some(frame.data);
                    }
                    if !ack_channel_completed
                        && pages_during_reveal.len() == usize::from(total.div_ceil(8))
                    {
                        assert_eq!(large.get_state(), ProtocolState::Verifying);
                        ack_channel_completed = true;
                    }
                } else if ack_channel_completed {
                    // Reveal can complete without every ACK; lose control frames
                    // until the independently useful ACK channel has covered all pages.
                    large.process_scanned_qr(&frame.data);
                }
            }
            if let Some(frame) = large.get_display_qr() {
                if let StageQr::Data { chunk_total, .. } = parse_qr(&frame.data).unwrap() {
                    total = chunk_total;
                }
                small.process_scanned_qr(&frame.data);
            }
            if small.get_state() == ProtocolState::Finalized
                && large.get_state() == ProtocolState::Finalized
            {
                break;
            }
            clock.advance(Duration::from_millis(60));
        }

        assert_eq!(small.get_state(), ProtocolState::Finalized);
        assert_eq!(large.get_state(), ProtocolState::Finalized);
        assert_eq!(small.get_received_data(), Some(vec![0xA1; large_size]));
        assert_eq!(large.get_received_data(), Some(Vec::new()));
        assert!(ack_channel_completed);
        assert!(dropped_higher_page);
        assert_eq!(
            pages_during_reveal,
            (0..total.div_ceil(8)).collect::<BTreeSet<_>>(),
        );
    }
}
