//! Wire conformance tests against the official Go driver layout (dm8 8.1.4.80).
//!
//! Encoder tests assert the frame/payload layout the server expects
//! (reference: dm8/zq.go). Decoder fixtures use real frames captured from a
//! live DM 8.1.2.128 server via scripts/capture_fixtures.py.

use dameng_protocol::message::{
    encode_ope_frame, BindExec2Message, BindParam, ExecResponse, ParameterDirection,
};
use dameng_types::encoding::ServerEncoding;

// ---- fixtures captured from live server (see scripts/capture_fixtures.py) ----

/// ACK header reserved area (frame bytes 20-63): retSqlType=160, colCount=1,
/// updateCount=1, rowCount=1, rsBdta=0.
const SELECT_HEADER: &str = "a00001000100000000000000000000010000000000000000ffff000000000028bb2100000000000000000000";

/// SELECT CAST('2024-06-15 10:30:00.123456' AS TIMESTAMP) AS TS — DATETIME cell
/// e8 07 7b ca 03 80 c4 03 (Go packed layout, h.go dmdtDecodeFast).
const TS_PAYLOAD: &str = "1000000008000000060000000100000004000000000001000200090000000000545349494d455354414d50160000000000000000000c000800e8077bca0380c403";

/// SELECT CAST(12.34 AS DECIMAL(10,2)) — cell c1 0d 23 (exp=0, digits 1234, weight -2).
const DECIMAL_PAYLOAD: &str = "090000000a00000002000000010000000400000000000100010003000000000044444543110000000000000000000c000300c10d23";

/// SELECT CAST(12345 AS DECIMAL(10,2)) — cell c3 02 18 2e (exp=2, digits 012345, weight 0).
const DECIMAL_INT_PAYLOAD: &str = "090000000a00000002000000010000000400000000000100010003000000000044444543120000000000000000000c000400c302182e";

/// SELECT CAST('' AS VARCHAR(10)) — cell_len = 0 (empty, NOT NULL).
const EMPTY_STR_PAYLOAD: &str = "020000000a00000000000000010000000400000000000100010007000000000045564152434841520e0000000000000000000c000000";

fn utf8() -> ServerEncoding {
    ServerEncoding::Utf8
}

fn hex(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}

// ========================================================================
// Encoder conformance
// ========================================================================

/// Go: NULL marker is u16 0xFFFE (Dm_build_60, zq.go:139/1186);
/// off-row/long data is u16 0xFFFF (Dm_build_61) + i32 length + data
/// (zq.go:141/1192-1196).
#[test]
fn bind_exec2_null_and_offrow_markers_match_go() {
    let null_param = BindParam {
        type_name: "INT".into(),
        type_code: 7,
        precision: 0,
        scale: 0,
        direction: ParameterDirection::Input,
        value: None,
    };
    let big_param = BindParam {
        type_name: "VARCHAR".into(),
        type_code: 2,
        precision: 0,
        scale: 0,
        direction: ParameterDirection::Input,
        value: Some(vec![b'A'; 0x1_0000]), // 65536 > 0xFFFF
    };
    let payload = BindExec2Message::new(true, false, vec![null_param, big_param])
        .encode_payload();

    // Payload = descriptors first: 2 × 13 bytes (ioType + colType + prec + scale)
    let d = 2 * 13;
    let marker_null = u16::from_le_bytes([payload[d], payload[d + 1]]);
    assert_eq!(marker_null, 0xFFFE, "NULL must be 0xFFFE per Go (Dm_build_60); got {marker_null:#06x}");

    let marker_big = u16::from_le_bytes([payload[d + 2], payload[d + 3]]);
    assert_eq!(marker_big, 0xFFFF, "off-row marker must be 0xFFFF per Go (Dm_build_61); got {marker_big:#06x}");
    let len = u32::from_le_bytes([
        payload[d + 4],
        payload[d + 5],
        payload[d + 6],
        payload[d + 7],
    ]);
    assert_eq!(len as usize, 0x1_0000, "off-row length must follow the 0xFFFF marker as i32");
}

/// Go: IO_TYPE_IN = 0 (zb.go:25). The descriptor's first byte for an input
/// parameter must be 0, and the payload starts with descriptors (no option
/// block — options live in the frame header).
#[test]
fn bind_exec2_io_type_in_is_zero_and_payload_starts_with_descriptors() {
    let p = BindParam {
        type_name: "INT".into(),
        type_code: 7,
        precision: 0,
        scale: 0,
        direction: ParameterDirection::Input,
        value: Some(vec![1, 2, 3, 4]),
    };
    let payload = BindExec2Message::new(true, false, vec![p]).encode_payload();
    assert_eq!(payload[0], 0, "ioType for an input parameter must be 0 (Go IO_TYPE_IN)");
    assert_eq!(i32::from_le_bytes(payload[1..5].try_into().unwrap()), 7, "colType must be the wire code");
    assert_eq!(u16::from_le_bytes([payload[13], payload[14]]), 4, "value length must follow descriptors");
}

/// Go BIND_EXEC2 carries its execution options in the frame-header parameter
/// area bytes 20-63 (zq.go:994-1057): autoCommit@20, paramCount u16@21,
/// byte=1@23, batchCount i64@24 = 1, cursorUpdateRow@32, maxRows@40
/// (INT64_MAX), queryTimeout -1@52. The payload holds descriptors + values only.
#[test]
fn bind_exec2_options_live_in_frame_header_not_payload() {
    let p = BindParam {
        type_name: "INT".into(),
        type_code: 7,
        precision: 0,
        scale: 0,
        direction: ParameterDirection::Input,
        value: Some(vec![1, 2, 3, 4]),
    };
    let msg = BindExec2Message::new(true, false, vec![p]);
    let frame = msg.encode_frame(0);

    assert_eq!(frame[20], 1, "autoCommit must be in header byte 20 (Go dm_build_275)");
    let param_count = u16::from_le_bytes([frame[21], frame[22]]);
    assert_eq!(param_count, 1, "paramCount must be in header bytes 21-22");
    assert_eq!(frame[23], 1, "header byte 23 must be 1 (Go writes a constant 1)");
    let batch = i64::from_le_bytes(frame[24..32].try_into().unwrap());
    assert_eq!(batch, 1, "batchCount must be 1");
    let max_rows = i64::from_le_bytes(frame[40..48].try_into().unwrap());
    assert_eq!(max_rows, i64::MAX, "maxRows must be INT64_MAX when unlimited");
    let timeout = i32::from_le_bytes(frame[52..56].try_into().unwrap());
    assert_eq!(timeout, -1, "unset queryTimeout must be -1 (zq.go:1018-1022), not 0");
}

/// Async clients execute via OPE(91) — the frame must carry the official exec
/// options in header bytes 20-63 (dm_build_275).
#[test]
fn ope91_header_carries_go_exec_options() {
    use dameng_protocol::message::ExecMessage;
    let exec = ExecMessage::new("UPDATE t SET a = 1", 0);
    let frame = encode_ope_frame(0, true, false, &exec.encode_payload());

    assert_eq!(frame[20], 1, "OPE(91) autoCommit must be in header byte 20");
    let param_count = u16::from_le_bytes([frame[21], frame[22]]);
    assert_eq!(param_count, 0, "paramCount must be 0 for a param-less OPE");
    assert_eq!(frame[23], 1, "header byte 23 must be 1");
    let batch = i64::from_le_bytes(frame[24..32].try_into().unwrap());
    assert_eq!(batch, 1, "batchCount must be 1");
    let max_rows = i64::from_le_bytes(frame[40..48].try_into().unwrap());
    assert_eq!(max_rows, i64::MAX, "maxRows must be INT64_MAX");
    let timeout = i32::from_le_bytes(frame[52..56].try_into().unwrap());
    assert_eq!(timeout, -1, "unset queryTimeout must be -1");
}

/// frame.rs: update_count is only parsed from result frames (ACK /
/// EXEC_RESPONSE); server_encoding only from STARTUP/LOGIN responses — the
/// two previously read overlapping bytes 24-31 / 28-31 unconditionally.
#[test]
fn frame_header_update_count_and_encoding_do_not_overlap() {
    use dameng_protocol::frame::Frame;
    use dameng_protocol::message::ACK;

    let mut hdr = Frame::new(ACK, 0, 0).encode();
    // update_count = 1<<32 → value byte 4 = 0x01 = header byte 28
    hdr[24..32].copy_from_slice(&(1u64 << 32).to_le_bytes());
    let mut cs = 0u8;
    for b in &hdr[0..19] {
        cs ^= b;
    }
    hdr[19] = cs;

    let mut buf = bytes::BytesMut::from(&hdr[..]);
    let f = Frame::parse(&mut buf).expect("parse");
    assert_eq!(f.update_count, 1u64 << 32);
    assert_eq!(f.server_encoding, 0, "server_encoding must not read DML frames' update_count bytes");
}

// ========================================================================
// Decoder conformance — real server frames
// ========================================================================

/// Wire truth: the DATETIME cell is 8 packed bytes (Go dmdtDecodeFast, h.go)
/// = 2024-06-15 10:30:00.123456.
#[test]
fn exec_response_timestamp_fixture_decodes() {
    let header = hex(SELECT_HEADER);
    let payload = hex(TS_PAYLOAD);
    let resp = ExecResponse::from_wire(&header, &payload, utf8()).expect("parse captured TIMESTAMP response");
    assert_eq!(resp.rows.len(), 1, "one row");
    assert_eq!(resp.col_count, 1);
    let v = resp.rows[0]
        .get_timestamp(0)
        .expect("DATETIME cell must decode to a timestamp string");
    assert_eq!(v, "2024-06-15 10:30:00.123456", "packed DATETIME must decode exactly");
}

/// Wire truth: DECIMAL(10,2) 12.34 arrives as 3 bytes (c1 0d 23) carrying
/// sign/exponent/digit-pairs (Go decodeDecimal, o.go:375-412).
#[test]
fn exec_response_decimal_fixture_decodes() {
    let header = hex(SELECT_HEADER);
    let payload = hex(DECIMAL_PAYLOAD);
    let resp = ExecResponse::from_wire(&header, &payload, utf8()).expect("parse captured DECIMAL response");
    let v = resp.rows[0].get_str(0).expect("DECIMAL must decode to text");
    assert_eq!(v, "12.34", "DECIMAL(10,2) weight/exp must be applied");
}

#[test]
fn exec_response_decimal_int_fixture_decodes() {
    let header = hex(SELECT_HEADER);
    let payload = hex(DECIMAL_INT_PAYLOAD);
    let resp = ExecResponse::from_wire(&header, &payload, utf8()).expect("parse captured DECIMAL response");
    let v = resp.rows[0].get_str(0).expect("DECIMAL must decode to text");
    assert_eq!(v, "12345.00", "integer-valued DECIMAL(10,2) keeps declared scale 2");
}

/// Wire truth: a zero-length cell is an EMPTY string, not NULL
/// (zq.go:1496-1505: only 0xFFFE is NULL; 0 is an empty value).
#[test]
fn exec_response_empty_string_is_not_null() {
    let header = hex(SELECT_HEADER);
    let payload = hex(EMPTY_STR_PAYLOAD);
    let resp = ExecResponse::from_wire(&header, &payload, utf8()).expect("parse captured empty-string response");
    let row = &resp.rows[0];
    assert!(!row.is_null(0), "empty string must not be reported as NULL");
    assert_eq!(row.get_str(0).unwrap_or_default(), "", "empty string decodes to empty text");
}
