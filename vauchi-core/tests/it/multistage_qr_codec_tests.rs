// SPDX-FileCopyrightText: 2026 Mattia Egloff <mattia.egloff@pm.me>
//
// SPDX-License-Identifier: AGPL-3.0-or-later

use vauchi_core::exchange::multistage::qr_codec::*;

// @internal
#[test]
fn test_parse_init_qr() {
    let _pubkey = [1u8; 32];
    let ephemeral = [2u8; 32];
    let commitment = [3u8; 32];
    let session_id = [4u8; 16];
    let qr = format_ini2_qr_with_relay(&session_id, &ephemeral, &commitment, "Alice", None);
    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Init {
            session_id: sid,
            ephemeral: eph,
            commitment_hash,
            display_name,
            relay_url,
        } => {
            assert_eq!(sid, session_id);
            assert_eq!(eph, ephemeral);
            assert_eq!(commitment_hash, commitment);
            assert_eq!(display_name, "Alice");
            assert!(relay_url.is_none());
        }
        _ => panic!("expected Init"),
    }
}

// @internal
#[test]
fn test_parse_data_qr() {
    let session_id = [5u8; 16];
    let ack_bitmap = vec![0, 0, 0b0000_0011];
    let payload = b"encrypted chunk data here";
    let qr = format_data_qr(&session_id, 2, 10, &ack_bitmap, payload);
    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Data {
            session_id: sid,
            chunk_idx,
            chunk_total,
            ack_bitmap: ack,
            crc: _,
            payload: p,
        } => {
            assert_eq!(sid, session_id);
            assert_eq!(chunk_idx, 2);
            assert_eq!(chunk_total, 10);
            assert_eq!(ack, vec![0, 0, 0b0000_0011]);
            assert_eq!(p, payload);
        }
        _ => panic!("expected Data"),
    }
}

// @internal
#[test]
fn test_parse_final_qr() {
    let session_id = [6u8; 16];
    let reveal_key = [7u8; 32];
    let tag = [9u8; 32];
    let qr = format_final_qr(&session_id, &reveal_key, &tag);
    assert!(qr.starts_with("CNF5"));
    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Final {
            session_id: sid,
            reveal_key: rk,
            tag: t,
        } => {
            assert_eq!(sid, session_id);
            assert_eq!(rk, reveal_key);
            assert_eq!(t, tag);
        }
        _ => panic!("expected Final"),
    }
}

// @internal
#[test]
fn a_final_frame_cut_short_is_rejected() {
    let mut qr = format_final_qr(&[6u8; 16], &[7u8; 32], &[9u8; 32]);
    qr.truncate(qr.len() - 5);
    assert!(parse_qr(&qr).is_err());
}

// @internal
#[test]
fn test_parse_unknown_prefix() {
    let result = parse_qr("UNKNOWN:data");
    result.expect_err("expected error");
}

// @internal
#[test]
fn test_data_qr_crc_integrity() {
    let session_id = [0u8; 16];
    let payload = b"test payload";
    let qr = format_data_qr(&session_id, 0, 1, &[0, 0, 0], payload);
    let parsed = parse_qr(&qr).unwrap();
    if let StageQr::Data {
        crc, payload: p, ..
    } = parsed
    {
        assert_eq!(crc, vauchi_core::exchange::multistage::crc16::compute(&p));
    } else {
        panic!("expected Data");
    }
}

// === Relay URL in INIT QR ===

// @internal
#[test]
fn test_init_qr_with_relay_url_and_noise_pubkey() {
    let session_id = [14u8; 16];
    let _pubkey = [15u8; 32];
    let ephemeral = [16u8; 32];
    let commitment = [17u8; 32];
    let relay_url = "https://relay.example.com";

    let qr = format_ini2_qr_with_relay(
        &session_id,
        &ephemeral,
        &commitment,
        "Carol",
        Some(relay_url),
    );

    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Init { relay_url: url, .. } => {
            assert_eq!(url.as_deref(), Some(relay_url));
        }
        _ => panic!("expected Init"),
    }
}

// @internal
#[test]
fn test_init_qr_without_relay_backward_compat() {
    // format_init_qr (no relay) should still parse correctly
    let session_id = [19u8; 16];
    let _pubkey = [20u8; 32];
    let ephemeral = [21u8; 32];
    let commitment = [22u8; 32];

    let qr = format_ini2_qr_with_relay(&session_id, &ephemeral, &commitment, "Dave", None);
    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Init {
            display_name,
            relay_url,
            ..
        } => {
            assert_eq!(display_name, "Dave");
            assert!(relay_url.is_none());
        }
        _ => panic!("expected Init"),
    }
}

// @internal
#[test]
fn test_init_qr_rejects_private_host_relay_url() {
    let session_id = [30u8; 16];
    let _pubkey = [31u8; 32];
    let ephemeral = [32u8; 32];
    let commitment = [33u8; 32];

    let qr = format_ini2_qr_with_relay(
        &session_id,
        &ephemeral,
        &commitment,
        "Evil",
        Some("https://127.0.0.1/evil"),
    );

    let result = parse_qr(&qr);
    assert!(result.is_err(), "private host relay URL should be rejected");
}

// @internal
#[test]
fn test_init_qr_rejects_insecure_scheme() {
    let session_id = [34u8; 16];
    let _pubkey = [35u8; 32];
    let ephemeral = [36u8; 32];
    let commitment = [37u8; 32];

    let qr = format_ini2_qr_with_relay(
        &session_id,
        &ephemeral,
        &commitment,
        "Evil",
        Some("http://relay.evil.com"),
    );

    let result = parse_qr(&qr);
    assert!(
        result.is_err(),
        "insecure scheme relay URL should be rejected"
    );
}

// @internal
#[test]
fn test_init_qr_truncated_before_flags() {
    let session_id = [38u8; 16];
    let _pubkey = [39u8; 32];
    let ephemeral = [40u8; 32];
    let commitment = [41u8; 32];

    let full_qr = format_ini2_qr_with_relay(&session_id, &ephemeral, &commitment, "X", None);

    // Truncate 2 chars (flags field) off the end
    let truncated = &full_qr[..full_qr.len() - 2];
    let result = parse_qr(truncated);
    assert!(result.is_err(), "truncated INIT QR should fail");
}

// === SHAK stage (accel-envelope co-location) ===

// @internal
#[test]
fn test_parse_shake_qr_roundtrips_sealed_envelope() {
    let session_id = [42u8; 16];
    // Opaque AEAD-sealed bytes (nonce || ct+tag) from the slice-1 core.
    let sealed = vauchi_core::exchange::multistage::accel_envelope::seal_envelope(
        &[0x11; 32],
        &session_id,
        &[0.0, 1.0, 2.5, 5.0, 8.0],
    );
    let qr = format_shake_qr(&session_id, &sealed);
    let parsed = parse_qr(&qr).unwrap();
    match parsed {
        StageQr::Shake {
            session_id: sid,
            sealed_envelope,
        } => {
            assert_eq!(sid, session_id);
            assert_eq!(sealed_envelope, sealed);
        }
        _ => panic!("expected Shake"),
    }
}

// @internal
#[test]
fn test_shake_qr_crc_rejects_corrupted_payload() {
    let session_id = [7u8; 16];
    // Two distinct envelopes → distinct CRC and payload regions.
    let sealed_a = vauchi_core::exchange::multistage::accel_envelope::seal_envelope(
        &[0x11; 32],
        &session_id,
        &[1.0; 10],
    );
    let sealed_b = vauchi_core::exchange::multistage::accel_envelope::seal_envelope(
        &[0x11; 32],
        &session_id,
        &[2.0; 40],
    );
    let qr_a = format_shake_qr(&session_id, &sealed_a);
    let qr_b = format_shake_qr(&session_id, &sealed_b);

    // Layout: prefix(4) + training header(8) + sid(24) + crc(3) + payload.
    // Splice A's crc onto B's payload → CRC describes A but covers B's
    // bytes → mismatch.
    let header_len = 4 + 8 + 24 + 3;
    let frankenstein = format!("{}{}", &qr_a[..header_len], &qr_b[header_len..]);
    let err = parse_qr(&frankenstein).unwrap_err();
    assert!(
        format!("{err:?}").contains("CrcMismatch"),
        "corrupted SHAK payload must fail CRC, got: {err:?}"
    );
}

// @internal
#[test]
fn test_shake_qr_fits_single_dense_qr() {
    // 300 samples → 301-byte envelope + 28 AEAD overhead = 329 sealed bytes.
    let session_id = [3u8; 16];
    let samples: Vec<f32> = (0..300)
        .map(|i| (i as f32 / 100.0).sin().abs() * 3.0)
        .collect();
    let sealed = vauchi_core::exchange::multistage::accel_envelope::seal_envelope(
        &[0x11; 32],
        &session_id,
        &samples,
    );
    let qr = format_shake_qr(&session_id, &sealed);
    // base45 expands bytes ~1.5×; well under QR alphanumeric capacity (~4296).
    assert!(
        qr.len() < 1000,
        "SHAK QR unexpectedly large: {} chars",
        qr.len()
    );
    // Roundtrips intact.
    assert!(matches!(parse_qr(&qr).unwrap(), StageQr::Shake { .. }));
}

// @internal
#[test]
fn a_scan_whose_prefix_boundary_splits_a_character_is_rejected() {
    // Any QR a camera sees reaches the parser; "é" is two bytes, so byte 4
    // falls inside it.
    let scanned = "abcé and more text";

    let result = parse_qr(scanned);

    assert!(matches!(result, Err(QrCodecError::UnknownPrefix)));
}

// @internal
#[test]
fn frame_length_sets_the_module_count_in_these_steps() {
    // The link-training design sizes every frame against these steps
    // (alphanumeric mode, error correction M): the last length that still
    // fits each QR version, and the first that no longer does.
    let steps = [
        (90, 33),
        (91, 37),
        (122, 37),
        (123, 41),
        (154, 41),
        (155, 45),
        (178, 45),
        (179, 49),
        (221, 49),
        (222, 53),
    ];

    for (chars, modules) in steps {
        let frame = "A".repeat(chars);
        let code = qrcode::QrCode::with_error_correction_level(&frame, qrcode::EcLevel::M)
            .expect("alphanumeric frame encodes");
        assert_eq!(code.width(), modules, "a {chars}-char frame");
    }
}

// @internal
#[test]
fn a_data_frame_acks_the_last_page_of_a_peer_sending_a_thousand_chunks() {
    let ack_bitmap = vec![124, 0, 0xAA];

    let frame = format_data_qr(&[7u8; 16], 999, 1000, &ack_bitmap, &[1, 2, 3, 4]);

    let StageQr::Data {
        chunk_idx,
        chunk_total,
        ack_bitmap: parsed_ack,
        payload,
        ..
    } = parse_qr(&frame).expect("frame parses")
    else {
        panic!("not a DATA frame");
    };
    assert_eq!(chunk_idx, 999);
    assert_eq!(chunk_total, 1000);
    assert_eq!(parsed_ack, ack_bitmap);
    assert_eq!(payload, vec![1, 2, 3, 4]);
}

// @internal
#[test]
fn a_data_frame_rejects_non_page_ack_lengths_before_decoding_the_payload() {
    use vauchi_core::exchange::multistage::base45;

    for byte_count in [1, 2, 4, 5, 7, 125, 1349] {
        let ack = base45::encode(&vec![0xFF; byte_count]);
        let mut frame = format_data_qr(&[7; 16], 0, 1, &[], &[1, 2, 3]);
        let length = format!(
            "{}{}",
            base45::digit((ack.len() / 45) as u8),
            base45::digit((ack.len() % 45) as u8),
        );
        frame.replace_range(45..47, &length);
        frame.insert_str(47, &ack);
        assert!(matches!(
            parse_qr(&frame),
            Err(QrCodecError::InvalidFieldLength { expected: 5, got }) if got == ack.len()
        ));
    }
}

// @internal
#[test]
fn the_unbounded_dat4_format_is_explicitly_retired() {
    let frame = format_data_qr(&[7; 16], 0, 1, &[0, 0, 1], &[1, 2, 3]);
    let old = frame.replacen("DAT5", "DAT4", 1);
    assert!(matches!(parse_qr(&old), Err(QrCodecError::OldFormat)));
}
