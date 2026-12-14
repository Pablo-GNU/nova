use nova_proto::*;

fn frame(kind: FrameKind, last: bool, stream_id: u32, seq: u32, payload: &[u8]) -> Frame {
    Frame {
        kind,
        last,
        stream_id,
        seq,
        payload: payload.to_vec(),
    }
}

#[test]
fn defaults() {
    assert_eq!(FRAME_HEADER_LEN, 10);
    assert_eq!(DEFAULT_MAX_FRAME_BYTES, 4096);
}

#[test]
fn exact_layout_big_endian() {
    let f = frame(FrameKind::Audio, false, 0x0102_0304, 0x0A0B_0C0D, b"xy");
    let b = encode_binary_frame(&f, DEFAULT_MAX_FRAME_BYTES).unwrap();
    assert_eq!(
        b,
        [0x01, 0x00, 1, 2, 3, 4, 0x0A, 0x0B, 0x0C, 0x0D, b'x', b'y']
    );
    let f = frame(FrameKind::Blob, true, 1, 0, b"");
    let b = encode_binary_frame(&f, DEFAULT_MAX_FRAME_BYTES).unwrap();
    assert_eq!(b, [0x02, 0x01, 0, 0, 0, 1, 0, 0, 0, 0]);
}

#[test]
fn roundtrip() {
    for f in [
        frame(FrameKind::Audio, false, 7, 0, &[1, 2, 3]),
        frame(FrameKind::Audio, true, u32::MAX, u32::MAX, &[9; 100]),
        frame(FrameKind::Blob, true, 2, 5, &[]),
    ] {
        let b = encode_binary_frame(&f, DEFAULT_MAX_FRAME_BYTES).unwrap();
        assert_eq!(decode_binary_frame(&b, DEFAULT_MAX_FRAME_BYTES).unwrap(), f);
    }
}

#[test]
fn reserved_flag_bits_are_ignored_on_decode() {
    let b = [0x01, 0xFE, 0, 0, 0, 1, 0, 0, 0, 0, 5];
    let f = decode_binary_frame(&b, 4096).unwrap();
    assert!(!f.last);
    let b = [0x01, 0xFF, 0, 0, 0, 1, 0, 0, 0, 0, 5];
    assert!(decode_binary_frame(&b, 4096).unwrap().last);
}

#[test]
fn unknown_kind_decodes_as_unknown_and_cannot_be_encoded() {
    let b = [0x7F, 0, 0, 0, 0, 1, 0, 0, 0, 0, 5];
    let f = decode_binary_frame(&b, 4096).unwrap();
    assert_eq!(f.kind, FrameKind::Unknown(0x7F));
    assert_eq!(f.payload, [5]);
    assert!(matches!(
        encode_binary_frame(&f, 4096),
        Err(FrameError::UnknownKind(0x7F))
    ));
    // 0x00 is not a defined kind either
    let b = [0x00, 0, 0, 0, 0, 1, 0, 0, 0, 0];
    assert_eq!(
        decode_binary_frame(&b, 4096).unwrap().kind,
        FrameKind::Unknown(0)
    );
}

#[test]
fn bounds_on_decode() {
    for n in 0..FRAME_HEADER_LEN {
        let b = vec![0x01u8; n];
        assert!(
            matches!(
                decode_binary_frame(&b, 4096),
                Err(FrameError::Truncated { .. })
            ),
            "{n}"
        );
    }
    // exactly the header is a valid empty frame
    assert!(decode_binary_frame(&[0x01, 0, 0, 0, 0, 1, 0, 0, 0, 0], 4096).is_ok());
    // total length == max is accepted, max + 1 rejected
    let mut b = vec![0u8; 100];
    b[0] = 0x01;
    assert!(decode_binary_frame(&b, 100).is_ok());
    assert!(matches!(
        decode_binary_frame(&b, 99),
        Err(FrameError::TooLarge { len: 100, max: 99 })
    ));
}

#[test]
fn bounds_on_encode() {
    let f = frame(FrameKind::Audio, false, 1, 0, &[0; 90]);
    assert!(encode_binary_frame(&f, 100).is_ok());
    assert!(matches!(
        encode_binary_frame(&f, 99),
        Err(FrameError::TooLarge { len: 100, max: 99 })
    ));
}
