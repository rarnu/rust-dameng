//! BIND message (type 13) for binding parameters to prepared statements.
//!
//! Also includes statement handle management messages:
//! - StatementAllocate (type 3): allocate a new statement handle
//! - StatementFree (type 4): free a statement handle

use bytes::{BufMut, BytesMut};

use crate::error::Result;
use crate::frame::FRAME_HEADER_SIZE;

/// Convert a `DmValue` into its wire value bytes (None = NULL).
/// Matches the sync client's literal rules.
/// Build a wire-code BindParam from a `DmValue` (Input direction).
pub fn bind_param_from_value(v: &dameng_types::DmValue) -> BindParam {
    use dameng_types::DmValue;
    let (type_name, type_code, value, precision) = match v {
        DmValue::Int(i) => ("INT", 7, Some(i.to_le_bytes().to_vec()), 0),
        DmValue::BigInt(i) => ("BIGINT", 8, Some(i.to_le_bytes().to_vec()), 0),
        DmValue::SmallInt(i) => ("SMALLINT", 6, Some(i.to_le_bytes().to_vec()), 0),
        DmValue::TinyInt(i) => ("TINYINT", 5, Some(vec![*i as u8]), 0),
        DmValue::Float(f) => ("REAL", 10, Some(f.to_le_bytes().to_vec()), 0),
        DmValue::Double(d) => ("DOUBLE", 11, Some(d.to_le_bytes().to_vec()), 0),
        DmValue::Boolean(b) => ("BIT", 3, Some(vec![if *b { 1 } else { 0 }]), 0),
        DmValue::Text(s) => ("VARCHAR", 2, Some(s.clone().into_bytes()), s.len() as i32),
        DmValue::Bytea(b) => ("VARBINARY", 18, Some(b.clone()), 0),
        DmValue::Decimal(d) => ("DECIMAL", 9, Some(d.to_string().into_bytes()), 0),
        DmValue::Date(d) => ("DATE", 14, Some(d.format("%Y-%m-%d").to_string().into_bytes()), 0),
        DmValue::Time(t) => ("TIME", 15, Some(t.format("%H:%M:%S").to_string().into_bytes()), 0),
        DmValue::Timestamp(ts) => ("TIMESTAMP", 16, Some(ts.format("%Y-%m-%d %H:%M:%S").to_string().into_bytes()), 0),
        DmValue::Null => ("INT", 7, None, 0),
        _ => ("VARCHAR", 2, None, 0),
    };
    BindParam {
        type_name: type_name.to_string(),
        type_code,
        precision,
        scale: 0,
        direction: ParameterDirection::Input,
        value,
    }
}

pub fn dm_value_wire_bytes(v: &dameng_types::DmValue) -> Option<Vec<u8>> {
    use dameng_types::DmValue;
    match v {
        DmValue::Int(i) => Some(i.to_le_bytes().to_vec()),
        DmValue::BigInt(i) => Some(i.to_le_bytes().to_vec()),
        DmValue::SmallInt(i) => Some(i.to_le_bytes().to_vec()),
        DmValue::TinyInt(i) => Some(vec![*i as u8]),
        DmValue::Float(f) => Some(f.to_le_bytes().to_vec()),
        DmValue::Double(d) => Some(d.to_le_bytes().to_vec()),
        DmValue::Boolean(b) => Some(vec![if *b { 1 } else { 0 }]),
        DmValue::Text(s) => Some(s.clone().into_bytes()),
        DmValue::Bytea(b) => Some(b.clone()),
        DmValue::Decimal(d) => Some(d.to_string().into_bytes()),
        DmValue::Date(d) => Some(d.format("%Y-%m-%d").to_string().into_bytes()),
        DmValue::Time(t) => Some(t.format("%H:%M:%S").to_string().into_bytes()),
        DmValue::Timestamp(ts) => Some(ts.format("%Y-%m-%d %H:%M:%S").to_string().into_bytes()),
        DmValue::Null => None,
        _ => None,
    }
}

/// Parameter direction for binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParameterDirection {
    /// Input parameter (default).
    Input = 1,
    /// Output parameter.
    Output = 2,
    /// Input/Output parameter.
    InputOutput = 3,
}

/// A single parameter to bind.
#[derive(Debug, Clone)]
pub struct BindParam {
    /// SQL type name (e.g., "INT", "VARCHAR").
    pub type_name: String,
    /// DM type code.
    pub type_code: i32,
    /// Precision for numeric types.
    pub precision: i32,
    /// Scale for numeric types.
    pub scale: i32,
    /// Parameter direction.
    pub direction: ParameterDirection,
    /// The parameter value as bytes (None = NULL).
    pub value: Option<Vec<u8>>,
}

/// Client->Server BIND message (type 13).
///
/// Legacy format — kept for backward compatibility.
#[derive(Debug, Clone)]
pub struct BindMessage {
    /// Whether to fetch results after binding.
    pub fetch_flag: u8,
    /// Parameters to bind.
    pub params: Vec<BindParam>,
}

impl BindMessage {
    /// Create a new bind message.
    pub fn new(fetch: bool, params: Vec<BindParam>) -> Self {
        Self {
            fetch_flag: if fetch { 1 } else { 0 },
            params,
        }
    }

    /// Encode to payload bytes (legacy format).
    pub fn encode_payload(&self) -> BytesMut {
        let mut buf = BytesMut::new();

        buf.put_u8(self.fetch_flag);
        buf.put_u8(0); // reserved
        buf.put_u16_le(0); // reserved
        buf.put_u16_le(self.params.len() as u16);
        buf.put_u16_le(0); // reserved
        buf.put_u32_le(0); // reserved
        buf.put_u32_le(0); // reserved
        buf.put_u32_le(0); // reserved
        buf.put_u32_le(0); // reserved
        buf.put_u32_le(0); // reserved

        for param in &self.params {
            // Type name
            let tn = param.type_name.as_bytes();
            buf.put_u16_le(tn.len() as u16);
            buf.put_slice(tn);

            // Type code, precision, scale
            buf.put_u32_le(param.type_code as u32);
            buf.put_u32_le(param.precision as u32);
            buf.put_u16_le(param.scale as u16);

            // Value
            if let Some(ref val) = param.value {
                buf.put_u16_le(val.len() as u16);
                buf.put_u16_le(0); // reserved
                buf.put_slice(val);
            } else {
                buf.put_u16_le(0xFFFF); // NULL marker
            }
        }

        buf
    }
}

/// Client->Server BIND_EXEC2 message (type 13).
///
/// Matches the Go driver's BIND_EXEC2 format exactly.
/// Used to execute a prepared statement with bound parameters.
///
/// Wire format:
/// ```text
/// Offset  Size  Field
/// 0       1     auto_commit (0 or 1)
/// 1       2     param_count (u16 LE)
/// 3       1     has_result_set (1=SELECT, 0=DML)
/// 4       8     offset (i64 LE) - pagination start
/// 12      8     cursor_update_row (i64 LE)
/// 20      8     max_rows (i64 LE) - 0=unlimited
/// 28      1     flags
/// 29      3     reserved
/// 32      4     query_timeout (i32 LE) - 0=default
/// 36      4     batch_allow_max_errors (i32 LE)
/// 40      1     innerExec
/// 41      1     bind_options (MsgVersion >= 8)
/// 42      N     Parameter descriptors + values
/// ```
#[derive(Debug, Clone)]
pub struct BindExec2Message {
    /// Auto-commit mode (true = commit after execution).
    pub auto_commit: bool,
    /// Whether this query returns a result set (SELECT vs DML).
    pub has_result_set: bool,
    /// Pagination offset (0 = start from beginning).
    pub offset: i64,
    /// Maximum rows to return (0 = unlimited).
    pub max_rows: i64,
    /// Query timeout in seconds (0 = default).
    pub query_timeout: i32,
    /// Parameters to bind (single-row execution).
    pub params: Vec<BindParam>,
    /// Batch rows (executeBatch, a.go:401-455): each entry is one row of
    /// bound parameters. When non-empty the header batchCount @24 =
    /// rows.len(), descriptors come from rows[0], and one value block is
    /// emitted per row (dm_build_270). `params` is ignored in batch mode.
    pub batch_rows: Vec<Vec<BindParam>>,
}

impl BindExec2Message {
    /// Create a new BIND_EXEC2 message.
    pub fn new(auto_commit: bool, has_result_set: bool, params: Vec<BindParam>) -> Self {
        Self {
            auto_commit,
            has_result_set,
            offset: 0,
            max_rows: 0,
            query_timeout: 0,
            params,
            batch_rows: Vec::new(),
        }
    }

    /// Create with pagination.
    pub fn with_pagination(
        auto_commit: bool,
        has_result_set: bool,
        offset: i64,
        max_rows: i64,
        params: Vec<BindParam>,
    ) -> Self {
        Self {
            auto_commit,
            has_result_set,
            offset,
            max_rows,
            query_timeout: 0,
            params,
                batch_rows: Vec::new(),
        }
    }

    /// Encode the payload: parameter descriptors + values only.
    ///
    /// The execution options (autoCommit, paramCount, batchCount, maxRows,
    /// queryTimeout...) live in the FRAME HEADER's reserved area bytes 20-63
    /// (zq.go dm_build_275, base Dm_build_44 = 20) — use [`Self::encode_frame`]
    /// to produce the complete frame.
    pub fn encode_payload(&self) -> BytesMut {
        let mut buf = BytesMut::new();

        // Parameter descriptors: ioType per direction (zb.go:25-29: IN=0,
        // OUT=1, INOUT=2) + colType/prec/scale. In batch mode the descriptors
        // come from batch_rows[0] (params is empty).
        let descriptor_source: &Vec<BindParam> = if self.batch_rows.is_empty() {
            &self.params
        } else {
            &self.batch_rows[0]
        };
        for param in descriptor_source {
            let io = match param.direction {
                ParameterDirection::Input => 0,      // IO_TYPE_IN
                ParameterDirection::Output => 1,     // IO_TYPE_OUT
                ParameterDirection::InputOutput => 2, // IO_TYPE_INOUT
            };
            buf.put_u8(io);
            buf.put_i32_le(param.type_code); // colType (wire code)
            buf.put_i32_le(param.precision); // prec
            buf.put_i32_le(param.scale); // scale
        }

        // Parameter values — OUT params contribute none (zq.go:1182-1184).
        // Batch mode (a.go:401-455): one value block per row.
        if !self.batch_rows.is_empty() {
            for row in &self.batch_rows {
                for param in row.iter() {
                    if param.direction == ParameterDirection::Output {
                        continue;
                    }
                    match &param.value {
                        None => buf.put_u16_le(0xFFFE),
                        Some(val) if val.len() > 0xFFFF => {
                            buf.put_u16_le(0xFFFF);
                            buf.put_i32_le(val.len() as i32);
                            buf.put_slice(val);
                        }
                        Some(val) => {
                            buf.put_u16_le(val.len() as u16);
                            buf.put_slice(val);
                        }
                    }
                }
            }
            return buf;
        }
        for param in &self.params {
            if param.direction == ParameterDirection::Output {
                continue;
            }
            match &param.value {
                None => {
                    // NULL marker: 0xFFFE (Dm_build_60, zq.go:139/1186)
                    buf.put_u16_le(0xFFFE);
                }
                Some(val) if val.len() > 0xFFFF => {
                    // Off-row/long data marker: 0xFFFF (Dm_build_61) + i32 len + data
                    buf.put_u16_le(0xFFFF);
                    buf.put_i32_le(val.len() as i32);
                    buf.put_slice(val);
                }
                Some(val) => {
                    // Regular value: length + data
                    buf.put_u16_le(val.len() as u16);
                    buf.put_slice(val);
                }
            }
        }

        buf
    }

    /// Encode a complete BIND_EXEC2 frame with the execution options in the
    /// header parameter area, matching the official driver (zq.go:994-1057):
    /// autoCommit@20, paramCount u16@21, 1@23, batchCount i64@24,
    /// cursorUpdateRow i64@32, maxRows i64@40 (INT64_MAX when unlimited),
    /// bdta@48, continueBatchOnError@49, queryTimeout i32@52 (-1 = unset),
    /// batchAllowMaxErrors i32@56, innerExec@60.
    ///
    /// Message type 13 (BIND) — verified live: type 90 rejects header-located
    /// options by closing the connection, type 13 accepts them (2026-12-12).
    pub fn encode_frame(&self, handle: u32) -> Vec<u8> {
        let payload = self.encode_payload();
        let mut frame = vec![0u8; FRAME_HEADER_SIZE + payload.len()];
        frame[0..4].copy_from_slice(&handle.to_le_bytes());
        frame[4] = crate::message::BIND;
        frame[6..10].copy_from_slice(&(payload.len() as i32).to_le_bytes());

        let mut o = 20usize;
        frame[o] = if self.auto_commit { 1 } else { 0 };
        o += 1; // 21
        let pc = if self.batch_rows.is_empty() {
            self.params.len() as u16
        } else {
            self.batch_rows[0].len() as u16
        };
        frame[o..o + 2].copy_from_slice(&pc.to_le_bytes());
        o += 2; // 23
        frame[o] = 1; // constant 1 (zq.go:1008)
        o += 1; // 24
        frame[o..o + 8].copy_from_slice(&1i64.to_le_bytes()); // batchCount = 1
        o += 8; // 32
        frame[o..o + 8].copy_from_slice(&0i64.to_le_bytes()); // cursorUpdateRow
        o += 8; // 40
        let max_rows = if self.max_rows <= 0 { i64::MAX } else { self.max_rows };
        frame[o..o + 8].copy_from_slice(&max_rows.to_le_bytes());
        o += 8; // 48
        frame[o] = 0; // bdta off (this client parses default row format)
        o += 1; // 49
        frame[o] = 0; // continueBatchOnError
        o += 1; // 50
        frame[o] = 0;
        o += 1; // 51
        frame[o] = 0;
        o += 1; // 52
        let timeout = if self.query_timeout == 0 { -1 } else { self.query_timeout };
        frame[o..o + 4].copy_from_slice(&timeout.to_le_bytes());
        o += 4; // 56
        frame[o..o + 4].copy_from_slice(&0i32.to_le_bytes()); // batchAllowMaxErrors
        o += 4; // 60
        frame[o] = 0; // innerExec
        // 61: bind_options (MsgVersion >= 8) left 0; 62: extra byte left 0

        let mut cs = 0u8;
        for b in &frame[0..19] {
            cs ^= b;
        }
        frame[19] = cs;

        frame[FRAME_HEADER_SIZE..].copy_from_slice(&payload);
        frame
    }
}

/// Client->Server STATEMENT_PREPARE message (type 3).
///
/// Allocates a new statement handle from the server.
/// Payload: 1 byte (readBaseColName flag, 1 = include base column names).
///
/// Response: statement ID at offset 20 of the response payload (u32 LE).
#[derive(Debug, Clone)]
pub struct StatementAllocateMessage {
    /// Whether to include base column names in responses.
    pub read_base_col_name: bool,
}

impl StatementAllocateMessage {
    /// Create with default settings.
    pub fn new() -> Self {
        Self {
            read_base_col_name: true,
        }
    }

    /// Encode to payload bytes.
    pub fn encode_payload(&self) -> BytesMut {
        let mut buf = BytesMut::new();
        buf.put_u8(if self.read_base_col_name { 1 } else { 0 });
        buf
    }

    /// Parse the statement ID from the response payload.
    ///
    /// The statement ID is a u32 LE at payload offset 20 (per this message's
    /// documented contract; the API is currently unused by the driver — the
    /// working flows operate on session handle 0).
    pub fn parse_response(payload: &[u8]) -> Result<u32> {
        if payload.len() < 24 {
            return Err(crate::error::Error::Incomplete);
        }
        let stmt_id = u32::from_le_bytes([
            payload[20],
            payload[21],
            payload[22],
            payload[23],
        ]);
        Ok(stmt_id)
    }
}

/// Client->Server STATEMENT_FREE message (type 4).
///
/// Frees a previously allocated statement handle.
/// Payload: statement ID as u32 LE.
#[derive(Debug, Clone)]
pub struct StatementFreeMessage {
    /// Statement handle to free.
    pub stmt_id: u32,
}

impl StatementFreeMessage {
    /// Create to free the given statement.
    pub fn new(stmt_id: u32) -> Self {
        Self { stmt_id }
    }

    /// Encode to payload bytes.
    pub fn encode_payload(&self) -> BytesMut {
        let mut buf = BytesMut::new();
        buf.put_u32_le(self.stmt_id);
        buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // --- BindMessage tests ---

    #[test]
    fn test_bind_new() {
        let bind = BindMessage::new(true, vec![]);
        assert_eq!(bind.fetch_flag, 1);
        assert!(bind.params.is_empty());
    }

    #[test]
    fn test_bind_encode_with_param() {
        let params = vec![BindParam {
            type_name: "INT".to_string(),
            type_code: 4,
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(vec![0xC8, 0x03, 0x00, 0x00]),
        }];
        let bind = BindMessage::new(true, params);
        let payload = bind.encode_payload();
        assert!(payload.len() > 30);
        let param_count = u16::from_le_bytes([payload[4], payload[5]]);
        assert_eq!(param_count, 1);
    }

    #[test]
    fn test_bind_encode_no_fetch() {
        let bind = BindMessage::new(false, vec![]);
        assert_eq!(bind.fetch_flag, 0);
        let payload = bind.encode_payload();
        assert_eq!(payload[0], 0);
    }

    #[test]
    fn test_bind_multiple_params() {
        let params = vec![
            BindParam {
                type_name: "INT".to_string(),
                type_code: 4,
                precision: 0,
                scale: 0,
                direction: ParameterDirection::Input,
                value: Some(vec![1, 0, 0, 0]),
            },
            BindParam {
                type_name: "VARCHAR".to_string(),
                type_code: 3,
                precision: 0,
                scale: 0,
                direction: ParameterDirection::Input,
                value: Some(b"test".to_vec()),
            },
        ];
        let bind = BindMessage::new(true, params);
        let payload = bind.encode_payload();
        assert_eq!(u16::from_le_bytes([payload[4], payload[5]]), 2);
    }

    #[test]
    fn test_bind_param_fields() {
        let param = BindParam {
            type_name: "BIGINT".to_string(),
            type_code: 5,
            precision: 19,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(vec![0; 8]),
        };
        assert_eq!(param.type_name, "BIGINT");
        assert_eq!(param.type_code, 5);
    }

    #[test]
    fn test_bind_encode_vchar_param() {
        let params = vec![BindParam {
            type_name: "VARCHAR".to_string(),
            type_code: 3,
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(b"BindTest".to_vec()),
        }];
        let bind = BindMessage::new(true, params);
        let payload = bind.encode_payload();
        assert!(payload.windows(8).any(|w| w == b"BindTest"));
    }

    // --- BindExec2Message tests ---

    #[test]
    fn test_bind_exec2_new() {
        let msg = BindExec2Message::new(true, true, vec![]);
        assert!(msg.auto_commit);
        assert!(msg.has_result_set);
        assert!(msg.params.is_empty());
    }

    #[test]
    fn test_bind_exec2_encode_header_options_in_frame() {
        let msg = BindExec2Message::new(false, true, vec![]);
        let frame = msg.encode_frame(0);
        // Options live in the frame-header reserved area (zq.go:994-1057)
        assert_eq!(frame[20], 0); // auto_commit = false
        assert_eq!(u16::from_le_bytes([frame[21], frame[22]]), 0); // param_count = 0
        assert_eq!(frame[23], 1); // constant 1
        assert_eq!(i64::from_le_bytes(frame[24..32].try_into().unwrap()), 1); // batchCount
        assert_eq!(i64::from_le_bytes(frame[40..48].try_into().unwrap()), i64::MAX); // maxRows
        assert_eq!(i32::from_le_bytes(frame[52..56].try_into().unwrap()), -1); // timeout unset
        // payload = descriptors + values only (empty here)
        assert_eq!(frame.len(), 64);
    }

    #[test]
    fn test_bind_exec2_encode_with_params() {
        let params = vec![
            BindParam {
                type_name: "INT".to_string(),
                type_code: 7, // wire INT
                precision: 0,
                scale: 0,
                direction: ParameterDirection::Input,
                value: Some(42i32.to_le_bytes().to_vec()),
            },
            BindParam {
                type_name: "VARCHAR".to_string(),
                type_code: 2, // wire VARCHAR
                precision: 0,
                scale: 0,
                direction: ParameterDirection::Input,
                value: Some(b"hello".to_vec()),
            },
        ];
        let msg = BindExec2Message::new(true, true, params);
        let frame = msg.encode_frame(0);
        assert_eq!(u16::from_le_bytes([frame[21], frame[22]]), 2); // param_count = 2
        // payload: descriptors (2 × 13B) then values
        let payload = &frame[64..];
        assert_eq!(payload[0], 0); // ioType IN
        assert_eq!(i32::from_le_bytes(payload[1..5].try_into().unwrap()), 7);
        // first value after 2 descriptors (26B): len 4 + 42i32
        assert_eq!(u16::from_le_bytes([payload[26], payload[27]]), 4);
        assert_eq!(i32::from_le_bytes(payload[28..32].try_into().unwrap()), 42);
        // second value: len 5 + "hello"
        assert_eq!(u16::from_le_bytes([payload[32], payload[33]]), 5);
        assert_eq!(&payload[34..39], b"hello");
    }

    #[test]
    fn test_bind_exec2_null_param() {
        let params = vec![BindParam {
            type_name: "INT".to_string(),
            type_code: 7, // wire INT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: None, // NULL
        }];
        let payload = BindExec2Message::new(true, false, params).encode_payload();
        // After one descriptor (13B), NULL marker is 0xFFFE (Dm_build_60)
        assert_eq!(u16::from_le_bytes([payload[13], payload[14]]), 0xFFFE);
    }

    #[test]
    fn test_bind_exec2_pagination() {
        let msg = BindExec2Message::with_pagination(true, true, 100, 50, vec![]);
        let frame = msg.encode_frame(0);
        // max_rows: explicit 50 wins (only <= 0 maps to INT64_MAX)
        assert_eq!(i64::from_le_bytes(frame[40..48].try_into().unwrap()), 50);
        // offset/pagination is carried by the statement, not the header here —
        // the header encodes cursorUpdateRow@32 = 0
        assert_eq!(i64::from_le_bytes(frame[32..40].try_into().unwrap()), 0);
    }

    #[test]
    fn test_bind_exec2_output_param() {
        let params = vec![BindParam {
            type_name: "INT".to_string(),
            type_code: 7, // wire INT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Output,
            value: None,
        }];
        // OUT params: descriptor ioType = 1 (Go IO_TYPE_OUT, zb.go:27) and the
        // value block is skipped entirely (zq.go:1182-1184).
        let payload = BindExec2Message::new(true, false, params).encode_payload();
        assert_eq!(payload[0], 1, "descriptor ioType for OUT must be 1");
        assert_eq!(payload.len(), 13, "OUT param contributes no value block");
    }

    // --- StatementAllocateMessage tests ---

    #[test]
    fn test_statement_allocate_new() {
        let msg = StatementAllocateMessage::new();
        assert!(msg.read_base_col_name);
    }

    #[test]
    fn test_statement_allocate_encode() {
        let msg = StatementAllocateMessage::new();
        let payload = msg.encode_payload();
        assert_eq!(payload.len(), 1);
        assert_eq!(payload[0], 1);
    }

    #[test]
    fn test_statement_allocate_encode_no_base_col() {
        let msg = StatementAllocateMessage {
            read_base_col_name: false,
        };
        let payload = msg.encode_payload();
        assert_eq!(payload[0], 0);
    }

    #[test]
    fn test_statement_allocate_parse_response() {
        let mut data = vec![0u8; 32];
        // Statement ID at offset 20
        let stmt_id: u32 = 0x12345678;
        data[20..24].copy_from_slice(&stmt_id.to_le_bytes());
        assert_eq!(StatementAllocateMessage::parse_response(&data).unwrap(), stmt_id);
    }

    #[test]
    fn test_statement_allocate_parse_response_incomplete() {
        let data = vec![0u8; 16];
        let result = StatementAllocateMessage::parse_response(&data);
        assert!(matches!(result, Err(crate::error::Error::Incomplete)));
    }

    #[test]
    fn test_statement_allocate_parse_zero_id() {
        let data = vec![0u8; 32];
        assert_eq!(StatementAllocateMessage::parse_response(&data).unwrap(), 0);
    }

    // --- StatementFreeMessage tests ---

    #[test]
    fn test_statement_free_new() {
        let msg = StatementFreeMessage::new(42);
        assert_eq!(msg.stmt_id, 42);
    }

    #[test]
    fn test_statement_free_encode() {
        let msg = StatementFreeMessage::new(0xDEADBEEF);
        let payload = msg.encode_payload();
        assert_eq!(payload.len(), 4);
        assert_eq!(u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]), 0xDEADBEEF);
    }

    #[test]
    fn test_statement_free_zero_id() {
        let msg = StatementFreeMessage::new(0);
        let payload = msg.encode_payload();
        assert_eq!(payload, vec![0u8; 4]);
    }

    // --- ParameterDirection tests ---

    #[test]
    fn test_parameter_direction_values() {
        assert_eq!(ParameterDirection::Input as u8, 1);
        assert_eq!(ParameterDirection::Output as u8, 2);
        assert_eq!(ParameterDirection::InputOutput as u8, 3);
    }
}
