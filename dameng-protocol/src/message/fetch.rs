//! FETCH message (type 7) for retrieving more rows from a result set.
//!
//! Based on Go driver wire format. The FETCH request uses absolute row positions
//! — the client specifies which row to start from, and the server returns a batch
//! of rows up to a byte budget.
//!
//! Request wire format (after 64-byte Frame header):
//! ```text
//! Offset  Size  Field
//! 0       20    Reserved (zeros)
//! 20      8     startRow (i64 LE) — starting row index (absolute, 0-based)
//! 28      8     endRow   (i64 LE) — ending row index (use i64::MAX for all remaining)
//! 36      2     cursorId (i16 LE) — result set cursor ID
//! 38      4     prefetchBytes (i32 LE) — max bytes to fetch, clamped [32, 65536]
//! ```
//!
//! Response wire format:
//! ```text
//! Offset  Size  Field
//! 0       20    Reserved
//! 20      8     updateCount (i64 LE) — total row count in result set
//! 28      4     rsSizeof    (i32 LE) — byte size of row data
//! 32      N     row data (same format as EXEC_RESPONSE inline rows)
//! ```

use bytes::{BufMut, BytesMut};
use std::sync::Arc;

use crate::error::Result;
use dameng_types::encoding::ServerEncoding;

use super::response::{Column, Row, NULL_MARKER, OFFROW_MARKER};

/// Default prefetch byte budget for FETCH requests.
pub const DEFAULT_PREFETCH_BYTES: i32 = 8192;

/// Minimum prefetch byte budget.
pub const MIN_PREFETCH_BYTES: i32 = 32;

/// Maximum prefetch byte budget.
pub const MAX_PREFETCH_BYTES: i32 = 65536;

/// Client->Server FETCH message (type 7).
///
/// Requests the next batch of rows from a previously executed query.
/// Uses absolute row positioning — `start_row` specifies which row to begin
/// fetching from, and the server returns up to `prefetch_bytes` of row data.
#[derive(Debug, Clone)]
pub struct FetchMessage {
    /// Starting row index (absolute, 0-based).
    pub start_row: i64,
    /// Ending row index (use i64::MAX to fetch all remaining).
    pub end_row: i64,
    /// Result set cursor ID.
    pub cursor_id: i16,
    /// Maximum bytes to fetch (clamped to [32, 65536]).
    pub prefetch_bytes: i32,
}

impl FetchMessage {
    /// Create a new fetch message.
    ///
    /// # Arguments
    /// * `start_row` — The row index to start fetching from (0-based, absolute).
    /// * `cursor_id` — The result set cursor ID from the initial query.
    /// * `prefetch_bytes` — The maximum bytes to fetch (clamped to [32, 65536]).
    pub fn new(start_row: i64, cursor_id: i16, prefetch_bytes: i32) -> Self {
        let clamped = prefetch_bytes.clamp(MIN_PREFETCH_BYTES, MAX_PREFETCH_BYTES);
        Self {
            start_row,
            end_row: i64::MAX, // Fetch all remaining rows
            cursor_id,
            prefetch_bytes: clamped,
        }
    }

    /// Create a new fetch message requesting from the given row, fetching all remaining.
    ///
    /// This is the most common case — fetch from a specific row position to the end.
    pub fn fetch_from(start_row: i64, cursor_id: i16) -> Self {
        Self::new(start_row, cursor_id, DEFAULT_PREFETCH_BYTES)
    }

    /// Encode to payload bytes.
    ///
    /// Wire format:
    /// - 20 bytes reserved (zeros)
    /// - startRow (i64 LE)
    /// - endRow (i64 LE)
    /// - cursorId (i16 LE)
    /// - prefetchBytes (i32 LE)
    pub fn encode_payload(&self) -> BytesMut {
        let mut buf = BytesMut::with_capacity(42);
        // 20 bytes reserved
        buf.put_bytes(0, 20);
        // startRow (i64 LE)
        buf.put_i64_le(self.start_row);
        // endRow (i64 LE)
        buf.put_i64_le(self.end_row);
        // cursorId (i16 LE)
        buf.put_i16_le(self.cursor_id);
        // prefetchBytes (i32 LE)
        buf.put_i32_le(self.prefetch_bytes);
        buf
    }
}

/// Response from a FETCH request (msg_type=7).
#[derive(Debug, Clone)]
pub struct FetchResponse {
    /// Total number of rows in the entire result set.
    pub total_row_count: i64,
    /// Column metadata (may be empty if already known from initial query).
    pub columns: Vec<Column>,
    /// Row data fetched in this batch.
    pub rows: Vec<Row>,
}

impl FetchResponse {
    /// Parse a FETCH response from the frame header reserved area + payload.
    ///
    /// Official layout (zq.go:1767-1802):
    /// - header @20: updateCount (i64 LE) — total rows in the result set
    /// - header @28: rowCount (u32 LE) — rows in this batch
    /// - payload offset 0: row data, parsed with the column count taken from
    ///   the statement's known columns (no column metadata in FETCH responses).
    pub fn from_wire(
        header_area: &[u8],
        payload: &[u8],
        columns: &[Column],
        server_encoding: ServerEncoding,
    ) -> Result<Self> {
        if header_area.len() < 44 {
            return Err(crate::error::Error::Incomplete);
        }
        let total_row_count =
            i64::from_le_bytes(header_area[0..8].try_into().unwrap()); // abs offset 20
        let row_count = u32::from_le_bytes(header_area[8..12].try_into().unwrap()); // abs 28
        let col_count = columns.len();

        let mut rows: Vec<Row> = Vec::new();
        let mut cur = 0usize;
        for _ in 0..row_count {
            if cur + 2 + 8 + 2 * col_count > payload.len() {
                break;
            }
            cur += 2; // row size + flags
            let rec_id = i64::from_le_bytes(payload[cur..cur + 8].try_into().unwrap());
            cur += 8;
            cur += 2 * col_count; // offsets table
            let mut values: Vec<Option<Vec<u8>>> = Vec::with_capacity(col_count);
            for _ in 0..col_count {
                if cur + 2 > payload.len() {
                    values.push(None);
                    continue;
                }
                let len = u16::from_le_bytes([payload[cur], payload[cur + 1]]);
                cur += 2;
                match len {
                    NULL_MARKER => values.push(None),
                    OFFROW_MARKER => {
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
                    }
                    n => {
                        if cur + n as usize > payload.len() {
                            values.push(None);
                            continue;
                        }
                        values.push(Some(payload[cur..cur + n as usize].to_vec()));
                        cur += n as usize;
                    }
                }
            }
            let mut row = Row::new(values, Arc::new(columns.to_vec()), server_encoding);
            row.row_id = (rec_id & 0xffff) as u16;
            rows.push(row);
        }

        Ok(FetchResponse {
            total_row_count,
            columns: vec![],
            rows,
        })
    }

    /// Check if there are more rows to fetch.
    pub fn has_more(&self, current_pos: usize) -> bool {
        current_pos < self.total_row_count as usize
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dameng_types::encoding::ServerEncoding;

    /// A FETCH response header with total=100 rows and 1 row in this batch.
    #[test]
    fn fetch_response_parses_header_counts() {
        let mut header = [0u8; 44];
        header[0..8].copy_from_slice(&100i64.to_le_bytes()); // @20 total
        header[8..12].copy_from_slice(&1u32.to_le_bytes()); // @28 batch rows
        // payload: one row of one INT column = [size][flags][rec_id 8B][offset 2B][len 2B][4B data]
        let mut payload = vec![0u8; 2 + 8 + 2 + 2 + 4];
        payload[12] = 4; // cell length u16 LE at 12..14 = 4
        payload[14..18].copy_from_slice(&7i32.to_le_bytes());

        let col = Column {
            name: "N".into(),
            type_code: crate::message::response::code::INT,
            type_name: "INT".into(),
            precision: 10,
            scale: 0,
            nullable: true,
            display_size: 0,
            table_name: String::new(),
            schema_name: String::new(),
            lob_tab_id: 0,
            lob_col_id: 0,
        };
        let resp = FetchResponse::from_wire(&header, &payload, &[col], ServerEncoding::Utf8)
            .expect("parse");
        assert_eq!(resp.total_row_count, 100);
        assert_eq!(resp.rows.len(), 1);
        assert_eq!(resp.rows[0].get_i32(0).unwrap(), 7);
    }

    #[test]
    fn fetch_request_encodes_absolute_positions() {
        let f = FetchMessage::new(10, 3, 4096);
        let payload = f.encode_payload();
        assert_eq!(i64::from_le_bytes(payload[20..28].try_into().unwrap()), 10);
        assert_eq!(i64::from_le_bytes(payload[28..36].try_into().unwrap()), i64::MAX);
        assert_eq!(i16::from_le_bytes(payload[36..38].try_into().unwrap()), 3);
        assert_eq!(i32::from_le_bytes(payload[38..42].try_into().unwrap()), 4096);
    }
}
