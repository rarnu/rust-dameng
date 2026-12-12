//! EXEC/ACK response parsing — official DM wire model (dm8/zq.go).
//!
//! The server's execution result carries its parameters in the 64-byte frame
//! header's reserved area (bytes 20-63, "execRetInfo", zq.go:1223-1268):
//! ```text
//!   20  u16  ret_sql_type (160/162 = SELECT, 157/158/159 = batch DML, ...)
//!   22  u16  col_count
//!   24  i64  update_count (affected rows for DML)
//!   32  u16  out_params
//!   34  u8   rs_updatable
//!   35  u16  row_count (rows in this response)
//!   39  i32  print_len
//!   SELECT (160/162):
//!   43  u8   rs_bdta (2 = BDTA rowset)
//!   44  u16  sentinel (0xFFFF)
//!   46  5B   reserved            -> 51
//!   else:
//!   43  i64  row_id              -> 51
//!   51  i32  exec_id
//!   55  i32  rs_cache_offset
//!   59  u8   flags (bit0 = per-row update counts)
//!   60  i32  trx_status
//! ```
//! The payload holds, in order: column metadata — one uniform 32-byte header
//! per column (zq.go:1396-1460) — then rows (zq.go:1474-1519):
//! ```text
//! per row:  2B skipped (size + flags), rec_id i64, offsets table 2*cols,
//!           per column: u16 len; 0xFFFE = NULL, 0xFFFF = off-row
//!           (u32 len + data), 0 = empty value, else len bytes of data
//! ```
//! Column cell values are interpreted by the column's WIRE type code
//! (dm8/zzn.go): DATETIME cells are packed bit fields (h.go dmdtDecodeFast),
//! DECIMAL cells carry sign/exponent/digit-pairs (o.go decodeDecimal), and
//! BLOB/CLOB cells are NBLOB-headed ([flag u8][id i64][len i32][data] when
//! in-row).

use std::sync::Arc;

use crate::error::{Error, Result};
use dameng_types::encoding::{decode_from_server, ServerEncoding};
use dameng_types::{DmValue, DmValueType};


/// Decode a server error message: UTF-8 first, then the session encoding
/// (GB18030 etc.). Shared by sync and async clients.
pub fn decode_error_msg(server_encoding: ServerEncoding, bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    decode_from_server(server_encoding, bytes)
}

/// Wire type codes (dm8/zzn.go:64-146). These are the authoritative values
/// carried in the column header `colType` field and in BIND descriptors.
pub mod code {
    pub const CHAR: i32 = 0;
    pub const VARCHAR2: i32 = 1;
    pub const VARCHAR: i32 = 2;
    pub const BIT: i32 = 3;
    pub const TINYINT: i32 = 5;
    pub const SMALLINT: i32 = 6;
    pub const INT: i32 = 7;
    pub const BIGINT: i32 = 8;
    pub const DECIMAL: i32 = 9;
    pub const REAL: i32 = 10;
    pub const DOUBLE: i32 = 11;
    pub const BLOB: i32 = 12;
    pub const BOOLEAN: i32 = 13;
    pub const DATE: i32 = 14;
    pub const TIME: i32 = 15;
    pub const DATETIME: i32 = 16;
    pub const BINARY: i32 = 17;
    pub const VARBINARY: i32 = 18;
    pub const CLOB: i32 = 19;
    pub const INTERVAL_YM: i32 = 20;
    pub const INTERVAL_DT: i32 = 21;
    pub const TIME_TZ: i32 = 22;
    pub const DATETIME_TZ: i32 = 23;
    pub const XDEC_INT32: i32 = 24;
    pub const XDEC_INT64: i32 = 25;
    pub const DATETIME2: i32 = 26;
    pub const DATETIME2_TZ: i32 = 27;
    pub const NULL: i32 = 28;
}

/// retSqlType values that carry a result set (zq.go:1290-1302).
pub const RET_SQL_SELECT_OPE: u16 = 160; // Dm_build_110 = 127 + 33
pub const RET_SQL_SELECT: u16 = 162; // Dm_build_111 = 127 + 35

const LOCAL_DATETIME_SCALE_MASK: i32 = 0x1000;
const ORACLE_DATE_SCALE_MASK: i32 = 0x2000;
const ORACLE_FLOAT_SCALE_MASK: i32 = 0x81;

pub const NULL_MARKER: u16 = 0xFFFE; // Dm_build_60 (zq.go:1496-1505)
pub const OFFROW_MARKER: u16 = 0xFFFF; // Dm_build_65

const NBLOB_HEAD_IN_ROW: u8 = 0x01; // LOB_IN_ROW (zn.go/k.go)

// ---------------------------------------------------------------------------
// execRetInfo
// ---------------------------------------------------------------------------

/// Execution result parameters, read from the frame header's reserved area
/// (bytes 20-63 of the 64-byte frame header).
#[derive(Debug, Clone, Default)]
pub struct ExecRetInfo {
    pub ret_sql_type: u16,
    pub col_count: u16,
    pub update_count: i64,
    pub row_count: u16,
    pub rs_bdta: bool,
    /// Header @43 (non-SELECT branch): rowid of the affected row — the
    /// auto-increment/identity value when update_count == 1 (dm_build_334).
    pub row_id: i64,
    /// Header @59: bit0 = per-row update counts follow, bit1 = lastInsertId
    /// list follows in the payload (dm_build_334).
    pub flags: u8,
    /// Payload-parsed lastInsertId (MsgVersion<8 servers with flags bit1).
    pub last_insert_id: i64,
    /// OUT-parameter count from header @32 (zq.go dm_build_298).
    pub out_params_count: u16,
    /// OUT-parameter values parsed from the payload tail (header @32 count,
    /// zq.go:1357-1392 dm_build_303) — mapped to the statement's OUT/INOUT
    /// slots by the client.
    pub out_params: Vec<Option<Vec<u8>>>,
    pub trx_status: i32,
}

impl ExecRetInfo {
    /// Parse from the 44 reserved bytes of a frame header (`frame[20..64]`).
    pub fn parse(area: &[u8]) -> Result<Self> {
        if area.len() < 44 {
            return Err(Error::Incomplete);
        }
        let ret_sql_type = u16::from_le_bytes([area[0], area[1]]);
        let col_count = u16::from_le_bytes([area[2], area[3]]);
        let update_count = i64::from_le_bytes(area[4..12].try_into().unwrap());
        let row_count = u16::from_le_bytes([area[15], area[16]]);
        let is_select = ret_sql_type == RET_SQL_SELECT_OPE || ret_sql_type == RET_SQL_SELECT;
        let rs_bdta = is_select && area[23] == 2; // Dm_build_123
        let row_id = if is_select {
            0
        } else {
            i64::from_le_bytes(area[23..31].try_into().unwrap()) // @43
        };
        let flags = area[39]; // @59
        let out_params_count = u16::from_le_bytes([area[12], area[13]]); // @32
        let trx_status = i32::from_le_bytes(area[40..44].try_into().unwrap());
        Ok(Self {
            ret_sql_type,
            col_count,
            update_count,
            row_count,
            rs_bdta,
            row_id,
            flags,
            last_insert_id: 0,
            out_params_count,
            out_params: Vec::new(),
            trx_status,
        })
    }
}

// ---------------------------------------------------------------------------
// Column / Row
// ---------------------------------------------------------------------------

/// Column metadata from a query result.
#[derive(Debug, Clone)]
pub struct Column {
    /// Column name.
    pub name: String,
    /// DM wire type code (dm8/zzn.go).
    pub type_code: i32,
    /// Type name string as reported by the server.
    pub type_name: String,
    /// Precision for numeric types.
    pub precision: u32,
    /// Scale for decimal/datetime fractional types (mask bits stripped).
    pub scale: i16,
    /// Whether the column can be NULL.
    pub nullable: bool,
    /// Display size.
    pub display_size: u32,
    /// Table name.
    pub table_name: String,
    /// Schema name.
    pub schema_name: String,
    /// LOB tab_id (only set for BLOB/CLOB columns).
    pub lob_tab_id: i32,
    /// LOB col_id (only set for BLOB/CLOB columns).
    pub lob_col_id: u16,
}

/// A single row of data from a query result.
#[derive(Debug, Clone)]
pub struct Row {
    /// Row ID from the database (rec_id low 16 bits).
    pub row_id: u16,
    /// Column values as raw wire cells. `None` = NULL (0xFFFE marker);
    /// `Some(vec![])` = empty value.
    pub values: Vec<Option<Vec<u8>>>,
    /// Column metadata shared with the result set — accessors are type-aware.
    pub columns: Arc<Vec<Column>>,
    /// Server encoding for text decoding.
    pub encoding: ServerEncoding,
}

impl Row {
    pub fn new(values: Vec<Option<Vec<u8>>>, columns: Arc<Vec<Column>>, encoding: ServerEncoding) -> Self {
        Self {
            row_id: 0,
            values,
            columns,
            encoding,
        }
    }

    fn col(&self, idx: usize) -> Option<&Column> {
        self.columns.get(idx)
    }

    fn cell(&self, idx: usize) -> Result<&Vec<u8>> {
        self.values
            .get(idx)
            .and_then(|v| v.as_ref())
            .ok_or_else(|| Error::DecodeError(format!("column {} is NULL or out of range", idx)))
    }

    fn type_err(&self, idx: usize, target: &str) -> Error {
        let t = self.col(idx).map(|c| c.type_name.as_str()).unwrap_or("?");
        Error::DecodeError(format!(
            "cannot decode column {} (type {} #{}) as {}",
            idx, t, self.col(idx).map(|c| c.type_code).unwrap_or(-1), target
        ))
    }

    /// Strip the NBLOB head of an in-row LOB cell, returning the payload.
    /// Head: [flag u8 = 0x01][blob_id i64][len i32][data] (13 bytes).
    fn lob_in_row<'a>(cell: &'a [u8]) -> Option<&'a [u8]> {
        if cell.len() >= 13 && cell[0] == NBLOB_HEAD_IN_ROW {
            let len = i32::from_le_bytes(cell[9..13].try_into().unwrap()) as usize;
            if cell.len() >= 13 + len {
                return Some(&cell[13..13 + len]);
            }
        }
        None
    }

    fn is_lob_type(&self, idx: usize) -> bool {
        matches!(
            self.col(idx).map(|c| c.type_code),
            Some(code::BLOB) | Some(code::CLOB)
        )
    }

    /// INT-family decode: exact-width little-endian per wire type.
    fn int_bytes(&self, idx: usize, target: &str) -> Result<Vec<u8>> {
        let val = self.cell(idx)?;
        let tc = self.col(idx).map(|c| c.type_code).unwrap_or(-1);
        let width_ok = match tc {
            code::TINYINT | code::BIT | code::BOOLEAN => val.len() >= 1,
            code::SMALLINT => val.len() >= 2,
            code::INT | code::XDEC_INT32 => val.len() >= 4,
            code::BIGINT | code::XDEC_INT64 => val.len() >= 8,
            // text/decimal handled by callers via parse
            code::CHAR | code::VARCHAR | code::VARCHAR2 | code::DECIMAL => true,
            _ => false,
        };
        if !width_ok {
            return Err(self.type_err(idx, target));
        }
        Ok(val.clone())
    }

    /// Get an i32 value at the given column index (type-aware). Without
    /// column metadata, falls back to shape-based little-endian decoding.
    pub fn get_i32(&self, idx: usize) -> Result<i32> {
        let tc = self.col(idx).map(|c| c.type_code).unwrap_or(-1);
        if tc == -1 {
            let v = self.cell(idx)?;
            return match v.len() {
                1 => Ok(v[0] as i8 as i32),
                2 => Ok(i16::from_le_bytes([v[0], v[1]]) as i32),
                4 => Ok(i32::from_le_bytes(v[..4].try_into().unwrap())),
                8 => Ok(i64::from_le_bytes(v[..8].try_into().unwrap()) as i32),
                _ => Err(Error::DecodeError(format!("column {} too short for i32 ({} bytes)", idx, v.len()))),
            };
        }
        match tc {
            code::TINYINT | code::BIT | code::BOOLEAN => {
                let v = self.cell(idx)?;
                Ok(v[0] as i8 as i32)
            }
            code::SMALLINT => {
                let v = self.cell(idx)?;
                Ok(i16::from_le_bytes([v[0], v[1]]) as i32)
            }
            code::INT | code::XDEC_INT32 => {
                let v = self.cell(idx)?;
                Ok(i32::from_le_bytes(v[..4].try_into().unwrap()))
            }
            code::BIGINT | code::XDEC_INT64 => {
                let v = self.cell(idx)?;
                let n = i64::from_le_bytes(v[..8].try_into().unwrap());
                i32::try_from(n).map_err(|_| {
                    Error::DecodeError(format!("column {} i64 value {} out of i32 range", idx, n))
                })
            }
            code::CHAR | code::VARCHAR | code::VARCHAR2 => {
                let s = self.get_str(idx)?;
                s.trim().parse::<i32>().map_err(|_| self.type_err(idx, "i32"))
            }
            code::DECIMAL => {
                let s = self.decimal_string(idx)?;
                s.parse::<i32>().map_err(|_| self.type_err(idx, "i32"))
            }
            _ => {
                let _ = self.int_bytes(idx, "i32");
                Err(self.type_err(idx, "i32"))
            }
        }
    }

    /// Get an i64 value at the given column index (type-aware).
    pub fn get_i64(&self, idx: usize) -> Result<i64> {
        let tc = self.col(idx).map(|c| c.type_code).unwrap_or(-1);
        if tc == -1 {
            let v = self.cell(idx)?;
            return match v.len() {
                1 => Ok(v[0] as i8 as i64),
                2 => Ok(i16::from_le_bytes([v[0], v[1]]) as i64),
                4 => Ok(i32::from_le_bytes(v[..4].try_into().unwrap()) as i64),
                8 => Ok(i64::from_le_bytes(v[..8].try_into().unwrap())),
                _ => Err(Error::DecodeError(format!("column {} too short for i64 ({} bytes)", idx, v.len()))),
            };
        }
        match tc {
            code::TINYINT | code::BIT | code::BOOLEAN => {
                let v = self.cell(idx)?;
                Ok(v[0] as i8 as i64)
            }
            code::SMALLINT => {
                let v = self.cell(idx)?;
                Ok(i16::from_le_bytes([v[0], v[1]]) as i64)
            }
            code::INT | code::XDEC_INT32 => {
                let v = self.cell(idx)?;
                Ok(i32::from_le_bytes(v[..4].try_into().unwrap()) as i64)
            }
            code::BIGINT | code::XDEC_INT64 => {
                let v = self.cell(idx)?;
                Ok(i64::from_le_bytes(v[..8].try_into().unwrap()))
            }
            code::CHAR | code::VARCHAR | code::VARCHAR2 => {
                let s = self.get_str(idx)?;
                s.trim().parse::<i64>().map_err(|_| self.type_err(idx, "i64"))
            }
            code::DECIMAL => {
                let s = self.decimal_string(idx)?;
                s.parse::<i64>().map_err(|_| self.type_err(idx, "i64"))
            }
            _ => Err(self.type_err(idx, "i64")),
        }
    }

    /// Get an i16 value (type-aware).
    pub fn get_i16(&self, idx: usize) -> Result<i16> {
        let i = self.get_i32(idx)?;
        i16::try_from(i).map_err(|_| self.type_err(idx, "i16"))
    }

    /// Get an i8 value (type-aware).
    pub fn get_i8(&self, idx: usize) -> Result<i8> {
        let i = self.get_i32(idx)?;
        i8::try_from(i).map_err(|_| self.type_err(idx, "i8"))
    }

    /// Get the DECIMAL cell as its exact textual value (weight/scale applied).
    pub fn decimal_string(&self, idx: usize) -> Result<String> {
        let val = self.cell(idx)?;
        let col = self.col(idx);
        let scale = col.map(|c| c.scale).unwrap_or(0);
        decode_decimal_to_string(val, scale)
            .ok_or_else(|| Error::DecodeError(format!("column {} invalid DECIMAL cell", idx)))
    }

    /// Get a text value (type-aware). Numeric/temporal/decimal columns are
    /// converted to their textual form; binary columns raise a conversion
    /// error (use `get_bytes` for those).
    pub fn get_str(&self, idx: usize) -> Result<String> {
        let tc = self.col(idx).map(|c| c.type_code).unwrap_or(-1);
        match tc {
            code::CHAR | code::VARCHAR | code::VARCHAR2 => {
                let v = self.cell(idx)?;
                Ok(decode_from_server(self.encoding, v))
            }
            code::CLOB => {
                let v = self.cell(idx)?;
                if v.first() == Some(&0x02) {
                    return Err(Error::DecodeError(format!(
                        "column {} holds an out-of-row LOB locator — resolve it with Client::read_lob",
                        idx
                    )));
                }
                let data = Self::lob_in_row(v).unwrap_or(v);
                Ok(decode_from_server(self.encoding, data))
            }
            code::TINYINT | code::SMALLINT | code::INT | code::BIGINT | code::XDEC_INT32
            | code::XDEC_INT64 => {
                let i = self.get_i64(idx)?;
                Ok(i.to_string())
            }
            code::BIT | code::BOOLEAN => {
                let v = self.cell(idx)?;
                Ok(if v[0] != 0 { "1" } else { "0" }.to_string())
            }
            code::REAL | code::DOUBLE => {
                let f = self.get_f64(idx)?;
                Ok(format!("{}", f))
            }
            code::DECIMAL => self.decimal_string(idx),
            code::DATE | code::TIME | code::DATETIME | code::DATETIME2 | code::TIME_TZ
            | code::DATETIME_TZ | code::DATETIME2_TZ => self.datetime_string(idx),
            -1 => {
                // No column metadata: assume text (legacy behavior)
                let v = self.cell(idx)?;
                std::str::from_utf8(v)
                    .map(|s| s.to_string())
                    .map_err(|e| Error::DecodeError(format!("invalid UTF-8: {}", e)))
            }
            _ => Err(self.type_err(idx, "str")),
        }
    }

    /// Get an f64 value (type-aware).
    pub fn get_f64(&self, idx: usize) -> Result<f64> {
        let tc = self.col(idx).map(|c| c.type_code).unwrap_or(-1);
        match tc {
            code::REAL => {
                let v = self.cell(idx)?;
                Ok(f32::from_le_bytes(v[..4].try_into().unwrap()) as f64)
            }
            code::DOUBLE => {
                let v = self.cell(idx)?;
                Ok(f64::from_le_bytes(v[..8].try_into().unwrap()))
            }
            code::DECIMAL => {
                let s = self.decimal_string(idx)?;
                s.parse::<f64>().map_err(|_| self.type_err(idx, "f64"))
            }
            code::CHAR | code::VARCHAR | code::VARCHAR2 => {
                let s = self.get_str(idx)?;
                s.trim().parse::<f64>().map_err(|_| self.type_err(idx, "f64"))
            }
            code::TINYINT | code::SMALLINT | code::INT | code::BIGINT | code::XDEC_INT32
            | code::XDEC_INT64 => {
                let i = self.get_i64(idx)?;
                Ok(i as f64)
            }
            -1 => {
                let v = self.cell(idx)?;
                match v.len() {
                    4 => Ok(f32::from_le_bytes(v[..4].try_into().unwrap()) as f64),
                    8 => Ok(f64::from_le_bytes(v[..8].try_into().unwrap())),
                    _ => Err(Error::DecodeError(format!("column {} too short for f64", idx))),
                }
            }
            _ => Err(self.type_err(idx, "f64")),
        }
    }

    /// Get an f32 value (type-aware).
    pub fn get_f32(&self, idx: usize) -> Result<f32> {
        Ok(self.get_f64(idx)? as f32)
    }

    /// Check if the value at the given column index is NULL.
    /// A zero-length cell is an EMPTY value, not NULL (zq.go:1496-1505 — only
    /// the 0xFFFE marker means NULL).
    pub fn is_null(&self, idx: usize) -> bool {
        matches!(self.values.get(idx), None | Some(None))
    }

    /// Get raw bytes at the given column index. For BLOB/BINARY/VARBINARY
    /// cells carrying an in-row NBLOB head, the head is stripped and only the
    /// payload returned.
    pub fn get_bytes(&self, idx: usize) -> Result<Vec<u8>> {
        let v = self.cell(idx)?;
        if self.is_lob_type(idx) {
            if let Some(data) = Self::lob_in_row(v) {
                return Ok(data.to_vec());
            }
            // out-of-row locator: return a typed error instead of the raw
            // 21-byte NBLOB head (which is not the content).
            return Err(Error::DecodeError(format!(
                "column {} holds an out-of-row LOB locator — resolve it with Client::read_lob",
                idx
            )));
        }
        Ok(v.clone())
    }

    /// Get a temporal value (DATE/TIME/DATETIME/DATETIME2 and TZ variants) as
    /// a formatted string, decoding the packed bit fields (h.go
    /// dmdtDecodeFast). Text columns are returned as-is.
    pub fn datetime_string(&self, idx: usize) -> Result<String> {
        let v = self.cell(idx)?;
        let col = self.col(idx);
        let tc = col.map(|c| c.type_code).unwrap_or(-1);
        let scale = col.map(|c| c.scale).unwrap_or(0);
        decode_datetime_to_string(v, tc, scale)
            .ok_or_else(|| Error::DecodeError(format!("column {} invalid temporal cell ({} bytes)", idx, v.len())))
    }

    /// Alias kept for compatibility with earlier call sites: `TIMESTAMP`
    /// columns and the rest of the temporal family share one decoder.
    pub fn get_timestamp(&self, idx: usize) -> Result<String> {
        self.datetime_string(idx)
    }

    pub fn get_date(&self, idx: usize) -> Result<String> {
        self.datetime_string(idx)
    }

    /// Number of columns in this row.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the row has no columns.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Get a decoded DmValue at the given column index.
    pub fn get(&self, idx: usize, columns: &[Column]) -> Option<DmValue> {
        let data = self.values.get(idx)?.as_ref()?;
        if data.is_empty() {
            return Some(DmValue::Null);
        }
        let col = columns.get(idx)?;
        let dm_ty = DmValueType::from_type_code(col.type_code)?;
        dameng_types::decode_value(
            dm_ty,
            data,
            matches!(dm_ty, DmValueType::BLOB | DmValueType::CLOB)
                .then_some((col.lob_tab_id, col.lob_col_id as i16)),
        )
    }

    /// NULL-safe i32.
    pub fn get_opt_i32(&self, idx: usize) -> Result<Option<i32>> {
        if self.is_null(idx) {
            return Ok(None);
        }
        Ok(Some(self.get_i32(idx)?))
    }

    /// NULL-safe i64.
    pub fn get_opt_i64(&self, idx: usize) -> Result<Option<i64>> {
        if self.is_null(idx) {
            return Ok(None);
        }
        Ok(Some(self.get_i64(idx)?))
    }

    /// NULL-safe text.
    pub fn get_opt_str(&self, idx: usize) -> Result<Option<String>> {
        if self.is_null(idx) {
            return Ok(None);
        }
        Ok(Some(self.get_str(idx)?))
    }

    /// NULL-safe f64.
    pub fn get_opt_f64(&self, idx: usize) -> Result<Option<f64>> {
        if self.is_null(idx) {
            return Ok(None);
        }
        Ok(Some(self.get_f64(idx)?))
    }

    /// Lossy text (escape hatch for binary-ish data).
    pub fn get_string(&self, idx: usize) -> Result<String> {
        let v = self.cell(idx)?;
        Ok(String::from_utf8_lossy(v).into_owned())
    }

    /// Placeholder: find column index by name (case-insensitive match).
    pub fn column_index(&self, _columns: &[Column]) -> usize {
        0
    }
}

// ---------------------------------------------------------------------------
// Decoders
// ---------------------------------------------------------------------------

/// Go o.go `decodeDecimal` + `DmDecimal::String()` with declared scale.
/// Cell: [flag u8][digit-pair bytes...]; flag bit7 = sign, exp = flag - 0xC1
/// (positive) / 0x3E - flag (negative); each byte = one 2-digit pair
/// (byte - 1 positive / 101 - byte negative); weight = exp*2 - (len(digits)-2).
pub fn decode_decimal_to_string(data: &[u8], scale: i16) -> Option<String> {
    const FLAG_ZERO: u8 = 0x80;
    const FLAG_POSITIVE: i32 = 0xC1;
    const FLAG_NEGTIVE: i32 = 0x3E;
    const NUM_POSITIVE: i32 = 1;
    const NUM_NEGTIVE: i32 = 101;

    if data.is_empty() || data.len() > 21 {
        return None;
    }
    if data[0] == FLAG_ZERO || data.len() == 1 {
        return Some(pad_scale("0", 0, scale));
    }
    let positive = data[0] & FLAG_ZERO != 0;
    let flag = data[0] as i32;
    let exp = if positive { flag - FLAG_POSITIVE } else { FLAG_NEGTIVE - flag };

    let mut digits = String::new();
    for &b in &data[1..] {
        let digit = if positive { b as i32 - NUM_POSITIVE } else { NUM_NEGTIVE - b as i32 };
        if !(0..=99).contains(&digit) {
            break;
        }
        if digit < 10 {
            digits.push('0');
        }
        digits.push_str(&digit.to_string());
    }
    if digits.is_empty() {
        return None;
    }

    // weight = exp*2 - (len(digits) - 2)
    let weight = exp * 2 - (digits.len() as i32 - 2);
    let mut s = place_dot(&digits, weight);
    // strip a single leading '0' unless the string starts with "0."
    if s.len() > 1 && s.starts_with('0') && !s[1..].starts_with('.') {
        s = s[1..].to_string();
    }
    let negative = !positive;
    if negative && s != "0" {
        s = format!("-{}", s);
    }
    let frac_len = s.split_once('.').map(|(_, f)| f.len()).unwrap_or(0) as i16;
    Some(pad_scale(&s, frac_len, scale))
}

/// Insert the decimal point per weight (o.go DmDecimal::String).
fn place_dot(digits: &str, weight: i32) -> String {
    if weight > 0 {
        format!("{}{}", digits, "0".repeat(weight as usize))
    } else if weight < 0 {
        let mut d = digits.to_string();
        if d.len() < (-weight) as usize {
            d = format!("{}{}", "0".repeat((-weight) as usize - d.len() + 1), d);
        }
        let dot = (d.len() as i32 + weight) as usize;
        format!("{}.{}", &d[..dot], &d[dot..])
    } else {
        digits.to_string()
    }
}

fn pad_scale(s: &str, frac_len: i16, scale: i16) -> String {
    if scale <= 0 {
        return s.to_string();
    }
    if !s.contains('.') {
        if frac_len <= 0 {
            return format!("{}.{:0width$}", s, 0, width = scale as usize);
        }
        return s.to_string();
    }
    if frac_len < scale {
        format!("{}{}", s, "0".repeat((scale - frac_len) as usize))
    } else {
        s.to_string()
    }
}

/// Decode a packed temporal cell to text (h.go dmdtDecodeFast + dtToString).
/// Returns None for lengths that don't match any temporal precision.
pub fn decode_datetime_to_string(v: &[u8], type_code: i32, scale: i16) -> Option<String> {
    if v.len() < 3 {
        return None;
    }
    let rd_u16 = |off: usize| -> i32 { u16::from_le_bytes([v[off], v[off + 1]]) as i32 };

    let mut year;
    let month;
    let day;
    let mut hour = 0i32;
    let mut minute = 0i32;
    let mut second = 0i32;
    let mut nsec = 0i64;

    match v.len() {
        3 => {
            // DATE
            year = rd_u16(0) & 0x7FFF;
            if year > 9999 {
                year = i32::from(((year as u16) | 0x8000) as i16);
            }
            month = (((v[1] >> 7) & 0x1) as i32) + (((v[2] & 0x07) as i32) << 1);
            day = (((v[2] & 0xF8) >> 3) & 0x1f) as i32;
        }
        5 => {
            // TIME
            hour = (v[0] & 0x1F) as i32;
            minute = (((v[0] >> 5) & 0x07) + ((v[1] & 0x07) << 3)) as i32;
            second = (((v[1] >> 3) & 0x1f) + ((v[2] & 0x01) << 5)) as i32;
            nsec = ((((v[2] >> 1) & 0x7f) as i64)
                + (((v[3] & 0xff) as i64) << 7)
                + (((v[4] & 0x1F) as i64) << 15))
                * 1000;
            year = 1900;
            month = 1;
            day = 1;
        }
        8 => {
            // DATETIME
            year = rd_u16(0) & 0x7FFF;
            if year > 9999 {
                year = i32::from(((year as u16) | 0x8000) as i16);
            }
            month = (((v[1] >> 7) & 0x1) as i32) + (((v[2] & 0x07) as i32) << 1);
            day = (((v[2] & 0xF8) >> 3) & 0x1f) as i32;
            hour = (v[3] & 0x1F) as i32;
            minute = (((v[3] >> 5) & 0x07) + ((v[4] & 0x07) << 3)) as i32;
            second = (((v[4] >> 3) & 0x1f) + ((v[5] & 0x01) << 5)) as i32;
            nsec = ((((v[5] >> 1) & 0x7f) as i64)
                + (((v[6] & 0x00ff) as i64) << 7)
                + (((v[7] & 0x1F) as i64) << 15))
                * 1000;
        }
        9 => {
            // DATETIME2 — nanoseconds use 23-bit tail without ×1000
            year = rd_u16(0) & 0x7FFF;
            if year > 9999 {
                year = i32::from(((year as u16) | 0x8000) as i16);
            }
            month = (((v[1] >> 7) & 0x1) as i32) + (((v[2] & 0x07) as i32) << 1);
            day = (((v[2] & 0xF8) >> 3) & 0x1f) as i32;
            hour = (v[3] & 0x1F) as i32;
            minute = (((v[3] >> 5) & 0x07) + ((v[4] & 0x07) << 3)) as i32;
            second = (((v[4] >> 3) & 0x1f) + ((v[5] & 0x01) << 5)) as i32;
            nsec = (((v[5] >> 1) & 0x7f) as i64)
                + (((v[6] & 0x00ff) as i64) << 7)
                + (((v[7] & 0x00ff) as i64) << 15)
                + (((v[8] & 0x7F) as i64) << 23);
        }
        7 | 10 | 11 => {
            // TIME_TZ / DATETIME_TZ / DATETIME2_TZ — base part + trailing i16 tz
            let (base, tc_base) = if v.len() == 7 {
                (5usize, code::TIME)
            } else if v.len() == 10 {
                (8usize, code::DATETIME)
            } else {
                (9usize, code::DATETIME2)
            };
            let base_cell = &v[..base];
            let s = decode_datetime_to_string(base_cell, tc_base, scale)?;
            // Re-decode base to rebuild fields is redundant; format directly.
            let tz = i16::from_le_bytes([v[v.len() - 2], v[v.len() - 1]]);
            return Some(append_tz(&s, tz));
        }
        _ => return None,
    }

    let _ = type_code; // dispatch is length-based (mirrors h.go)
    let mut s = format!("{:04}-{:02}-{:02}", year, month, day);
    if v.len() >= 5 {
        s = format!(
            "{} {:02}:{:02}:{:02}",
            s, hour, minute, second
        );
        if scale > 0 && nsec > 0 {
            let frac = format!("{:09}", nsec);
            s = format!("{}.{}", s, &frac[..(scale as usize).min(9)]);
        }
    }
    Some(s)
}

fn append_tz(s: &str, tz_minutes: i16) -> String {
    let sign = if tz_minutes < 0 { '-' } else { '+' };
    let m = tz_minutes.unsigned_abs();
    format!("{}{}{:02}", s, sign, m)
}

// ---------------------------------------------------------------------------
// ExecResponse
// ---------------------------------------------------------------------------

/// Server->Client execution result (ACK 187 / EXEC_RESPONSE 129).
#[derive(Debug, Clone)]
pub struct ExecResponse {
    pub ret_sql_type: u16,
    pub col_count: u16,
    /// Affected rows for DML (header @24).
    pub update_count: i64,
    /// Rows in this response (header @35).
    pub row_count: u32,
    /// Auto-increment/identity value of the inserted row (dm_build_334):
    /// flags@59 bit1 clear + update_count==1 → header rowid@43;
    /// bit1 set → last i64 of the payload id list.
    pub last_insert_id: i64,
    /// OUT-parameter values (header @32 count; zq.go:1357-1392) in the order
    /// of the statement's OUT/INOUT parameter slots.
    pub out_params: Vec<Option<Vec<u8>>>,
    /// Per-row affected counts when flags@59 bit0 is set (batch execution,
    /// zq.go:1318-1335).
    pub update_counts: Vec<i64>,
    pub columns: Vec<Column>,
    pub rows: Vec<Row>,
    pub trx_status: i32,
}

impl ExecResponse {
    /// Parse from the frame-header reserved area (`frame[20..64]`) and payload.
    pub fn from_wire(
        header_area: &[u8],
        payload: &[u8],
        server_encoding: ServerEncoding,
    ) -> Result<Self> {
        let info = ExecRetInfo::parse(header_area)?;
        if info.rs_bdta {
            return Err(Error::DecodeError(
                "BDTA rowset format is not supported by this client".into(),
            ));
        }

        let mut cur = 0usize;
        let mut columns: Vec<Column> = Vec::with_capacity(info.col_count as usize);
        for _ in 0..info.col_count {
            let col = parse_column(payload, &mut cur, server_encoding)?;
            columns.push(col);
        }
        let col_arc: Arc<Vec<Column>> = Arc::new(columns.clone());

        // DML responses (col_count == 0, retSqlType 157/158/159): payload =
        // [flags bit0] i32 count + N×i64 per-row counts, then
        // [flags bit1] i32 rows + rows×i64 auto-increment ids (dm_build_334,
        // MsgVersion<8 servers — 8.1.2.x reports MsgVersion 6).
        let mut update_counts: Vec<i64> = Vec::new();
        let mut last_insert_id = if !info.rs_bdta && info.update_count == 1 {
            info.row_id // flags bit1 clear: rowid@43 IS the generated id
        } else {
            0
        };
        let mut pc = 0usize;
        if info.col_count == 0 && info.flags & 0x01 != 0 && pc + 4 <= payload.len() {
            let n = i32::from_le_bytes(payload[pc..pc + 4].try_into().unwrap()) as usize;
            pc += 4;
            for _ in 0..n {
                if pc + 8 > payload.len() {
                    break;
                }
                update_counts.push(i64::from_le_bytes(payload[pc..pc + 8].try_into().unwrap()));
                pc += 8;
            }
        }
        if info.col_count == 0 && info.flags & 0x02 != 0 && pc + 4 <= payload.len() {
            let n = i32::from_le_bytes(payload[pc..pc + 4].try_into().unwrap()) as usize;
            pc += 4;
            for _ in 0..n {
                if pc + 8 > payload.len() {
                    break;
                }
                last_insert_id = i64::from_le_bytes(payload[pc..pc + 8].try_into().unwrap());
                pc += 8;
            }
        }

        // OUT-parameter values (dm_build_303): sequential cells mapped to the
        // statement's OUT/INOUT slots in order.
        let mut out_params: Vec<Option<Vec<u8>>> = Vec::new();
        if info.out_params_count > 0 {
            for _ in 0..info.out_params_count {
                if cur + 2 > payload.len() {
                    out_params.push(None);
                    continue;
                }
                let len = u16::from_le_bytes([payload[cur], payload[cur + 1]]);
                cur += 2;
                match len {
                    NULL_MARKER => out_params.push(None),
                    OFFROW_MARKER => {
                        if cur + 4 > payload.len() {
                            out_params.push(None);
                            continue;
                        }
                        let dlen =
                            u32::from_le_bytes(payload[cur..cur + 4].try_into().unwrap()) as usize;
                        cur += 4;
                        if cur + dlen > payload.len() {
                            out_params.push(None);
                            continue;
                        }
                        out_params.push(Some(payload[cur..cur + dlen].to_vec()));
                        cur += dlen;
                    }
                    n => {
                        if cur + n as usize > payload.len() {
                            out_params.push(None);
                            continue;
                        }
                        out_params.push(Some(payload[cur..cur + n as usize].to_vec()));
                        cur += n as usize;
                    }
                }
            }
        }

        let mut rows: Vec<Row> = Vec::new();
        if info.col_count > 0 && info.row_count > 0 && cur < payload.len() {
            for _ in 0..info.row_count {
                if cur + 2 + 8 + 2 * info.col_count as usize > payload.len() {
                    break; // truncated response — keep what we have
                }
                cur += 2; // row size + flags (Go skips 2)
                let rec_id = i64::from_le_bytes(payload[cur..cur + 8].try_into().unwrap());
                cur += 8;
                cur += 2 * info.col_count as usize; // offsets table
                let mut values: Vec<Option<Vec<u8>>> = Vec::with_capacity(info.col_count as usize);
                for _ in 0..info.col_count {
                    if cur + 2 > payload.len() {
                        values.push(None);
                        continue;
                    }
                    let len = u16::from_le_bytes([payload[cur], payload[cur + 1]]);
                    cur += 2;
                    if len == NULL_MARKER {
                        values.push(None);
                    } else if len == OFFROW_MARKER {
                        if cur + 4 > payload.len() {
                            values.push(None);
                            continue;
                        }
                        let dlen =
                            u32::from_le_bytes(payload[cur..cur + 4].try_into().unwrap()) as usize;
                        cur += 4;
                        if cur + dlen > payload.len() {
                            values.push(None);
                            continue;
                        }
                        values.push(Some(payload[cur..cur + dlen].to_vec()));
                        cur += dlen;
                    } else {
                        let n = len as usize;
                        if cur + n > payload.len() {
                            values.push(None);
                            continue;
                        }
                        values.push(Some(payload[cur..cur + n].to_vec()));
                        cur += n;
                    }
                }
                let mut row = Row::new(values, col_arc.clone(), server_encoding);
                row.row_id = (rec_id & 0xffff) as u16;
                rows.push(row);
            }
        }

        Ok(Self {
            ret_sql_type: info.ret_sql_type,
            col_count: info.col_count,
            update_count: info.update_count,
            row_count: info.row_count as u32,
            last_insert_id,
            update_counts,
            out_params,
            columns,
            rows,
            trx_status: info.trx_status,
        })
    }

    pub fn has_rows(&self) -> bool {
        !self.rows.is_empty()
    }

    pub fn num_columns(&self) -> usize {
        self.columns.len()
    }

    pub fn num_rows(&self) -> usize {
        self.rows.len()
    }
}

/// Parse one uniform 32-byte column header + variable strings (zq.go:1396-1460).
fn parse_column(payload: &[u8], cur: &mut usize, encoding: ServerEncoding) -> Result<Column> {
    fn u16le(p: &[u8], off: usize) -> Result<u16> {
        if off + 2 > p.len() {
            return Err(Error::Incomplete);
        }
        Ok(u16::from_le_bytes([p[off], p[off + 1]]))
    }
    fn i32le(p: &[u8], off: usize) -> Result<i32> {
        if off + 4 > p.len() {
            return Err(Error::Incomplete);
        }
        Ok(i32::from_le_bytes(p[off..off + 4].try_into().unwrap()))
    }

    if *cur + 32 > payload.len() {
        return Err(Error::Incomplete);
    }
    let col_type = i32le(payload, *cur)?;
    let prec = i32le(payload, *cur + 4)?;
    let mut scale = i32le(payload, *cur + 8)?;
    let nullable = i32le(payload, *cur + 12)? != 0;
    let item_flag = u16le(payload, *cur + 16)?;
    // skip 4 + skip 2 (bytes 18-23)
    let name_len = u16le(payload, *cur + 24)? as usize;
    let type_name_len = u16le(payload, *cur + 26)? as usize;
    let table_len = u16le(payload, *cur + 28)? as usize;
    let schema_len = u16le(payload, *cur + 30)? as usize;
    *cur += 32;

    let take = |n: usize, cur: &mut usize| -> String {
        let end = (*cur + n).min(payload.len());
        let s = decode_from_server(encoding, &payload[*cur..end]);
        *cur = end;
        s
    };
    let name = take(name_len, cur);
    let type_name = take(type_name_len, cur);
    let table_name = take(table_len, cur);
    let schema_name = take(schema_len, cur);

    let lob = item_flag & 0x02 != 0;
    let (lob_tab_id, lob_col_id) = if lob {
        let tab = i32le(payload, *cur).unwrap_or(0);
        let cid = u16le(payload, *cur + 4).unwrap_or(0);
        *cur += 6;
        (tab, cid)
    } else {
        (0, 0)
    };

    // datetime scale masks (zq.go:1437-1450)
    let mut mask = 0i32;
    if col_type == code::DATETIME || col_type == code::DATETIME2 {
        if scale & LOCAL_DATETIME_SCALE_MASK != 0 {
            scale &= !LOCAL_DATETIME_SCALE_MASK;
            mask = 1;
        } else if scale & ORACLE_DATE_SCALE_MASK != 0 {
            scale &= !ORACLE_DATE_SCALE_MASK;
            mask = 2;
        }
    }
    // ORACLE float mask (zq.go:1451-1455)
    let precision = if col_type == code::DECIMAL && scale == ORACLE_FLOAT_SCALE_MASK {
        scale = -1;
        ((prec as f64) * 0.30103).round() as i32 + 1
    } else {
        prec
    };
    let _ = mask;

    Ok(Column {
        name,
        type_code: col_type,
        type_name,
        precision: precision.max(0) as u32,
        scale: scale as i16,
        nullable,
        display_size: 0,
        table_name,
        schema_name,
        lob_tab_id,
        lob_col_id,
    })
}
