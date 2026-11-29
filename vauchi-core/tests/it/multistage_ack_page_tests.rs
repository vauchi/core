// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

//! Fixed-size selective acknowledgements retain progress across reordered pages.

use proptest::prelude::*;
use vauchi_core::exchange::multistage::types::ChunkBitmap;

// @internal
#[test]
fn acknowledgement_pages_cover_every_chunk_and_merge_without_clearing_progress() {
    for total in [1, 7, 8, 9, 15, 16, 17, 56, 57, 1000, 9999, u16::MAX] {
        let mut sent = ChunkBitmap::new(total);
        for idx in 0..total {
            sent.mark_received(idx);
        }
        let page_count = total.div_ceil(8);
        let mut received = ChunkBitmap::new(total);
        for page_index in (0..page_count).rev() {
            let page = sent.ack_page(page_index).unwrap();
            assert_eq!(u16::from_le_bytes([page[0], page[1]]), page_index);
            assert!(received.merge_ack_page(page));
            assert!(received.merge_ack_page(page));
        }
        for chunk in 0..total {
            assert_eq!(received.has(chunk), sent.has(chunk));
        }
        assert_eq!(received.received_count(), total);
        assert_eq!(sent.ack_page(page_count), None);
        assert_eq!(sent.ack_page(u16::MAX), None);
    }
}

// @internal
#[test]
fn invalid_page_offsets_and_padding_do_not_change_acknowledgements() {
    for total in [0, 1, 7, 8, 9, 15, 16, 17, 56, 57, 1000, 9999] {
        let mut received = ChunkBitmap::new(total);
        received.mark_received(0);
        let before: Vec<_> = (0..total).filter(|index| received.has(*index)).collect();
        let [low, high] = total.div_ceil(8).to_le_bytes();
        assert!(!received.merge_ack_page([low, high, 0]));
        assert!(!received.merge_ack_page([255, 255, 255]));
        if !total.is_multiple_of(8) {
            let [low, high] = (total / 8).to_le_bytes();
            assert!(!received.merge_ack_page([low, high, 255]));
        }
        let after: Vec<_> = (0..total).filter(|index| received.has(*index)).collect();
        assert_eq!(after, before);
    }
}

proptest! {
    // @internal
    #[test]
    fn reordered_stale_pages_never_clear_or_invent_receipts(
        total in 1u16..10000,
        operations in prop::collection::vec((any::<u16>(), any::<u16>()), 1..150),
    ) {
        let mut received = ChunkBitmap::new(total);
        let mut advertised = ChunkBitmap::new(total);
        let mut remembered = Vec::new();
        let mut last_count = 0;
        for (chunk, page) in operations {
            received.mark_received(chunk % total);
            let page = page % total.div_ceil(8);
            let page = received.ack_page(page).unwrap();
            remembered.push(page);
            for old_page in remembered.iter().rev() {
                prop_assert!(advertised.merge_ack_page(*old_page));
            }
            prop_assert!(advertised.received_count() >= last_count);
            last_count = advertised.received_count();
            for index in 0..total {
                prop_assert!(!advertised.has(index) || received.has(index));
            }
        }
    }
}
