//! Server round-trip conformance tests for the sync `dameng` client.
//!
//! Each test documents a residual issue found by comparing the Rust driver
//! with the official Go driver (dm8 8.1.4.80); failing today = issue proven,
//! passing after a fix = regression contract.
//!
//! Run against a live DM server (default 127.0.0.1:5236):
//!   DM_TEST=1 DM_PASS=SYSDBA001 cargo test -p dameng --test server_roundtrip
//!
//! Skips silently when DM_TEST is unset, so the default suite stays green
//! without infrastructure.

use dameng::Client;
use std::time::Duration;

fn connect() -> Result<Client, Box<dyn std::error::Error>> {
    let host = std::env::var("DM_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port: u16 = std::env::var("DM_PORT")
        .unwrap_or_else(|_| "5236".into())
        .parse()
        .unwrap_or(5236);
    let user = std::env::var("DM_USER").unwrap_or_else(|_| "SYSDBA".into());
    let pass = std::env::var("DM_PASS").unwrap_or_else(|_| "SYSDBA001".into());
    let mut c = Client::new(&host, port);
    c.connect(&user, &pass)?;
    Ok(c)
}

fn gated() -> Option<Client> {
    if std::env::var("DM_TEST").is_err() {
        eprintln!("skip: DM_TEST not set");
        return None;
    }
    match connect() {
        Ok(c) => Some(c),
        Err(e) => {
            eprintln!("skip: server unreachable: {e}");
            None
        }
    }
}

/// Issue: DECIMAL decoding drops the exponent/weight — 12.34 comes back as
/// the raw digit value. Go applies weight in DmDecimal (o.go:129-164).
#[test]
fn decimal_roundtrip_keeps_scale() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_DEC");
    c.execute("CREATE TABLE DM_RT_DEC (D DECIMAL(10,2))").expect("create");
    c.execute("INSERT INTO DM_RT_DEC VALUES (12.34)").expect("insert");

    let rs = c.query("SELECT D FROM DM_RT_DEC").expect("select");
    let row = rs.first().unwrap();
    let v = row.get_str(0).expect("dec");
    assert_eq!(v, "12.34", "DECIMAL(10,2) round-trip must keep the fractional part");
    let _ = c.execute("DROP TABLE DM_RT_DEC");
}

/// Issue: get_timestamp implements a nonexistent 11-byte big-endian layout;
/// real cells are Go packed DATETIME bytes and decode as mojibake.
#[test]
fn timestamp_roundtrip_decodes_packed_datetime() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_TS");
    c.execute("CREATE TABLE DM_RT_TS (TS TIMESTAMP)").expect("create");
    c.execute("INSERT INTO DM_RT_TS VALUES ('2024-06-15 10:30:00.123456')")
        .expect("insert");

    let rs = c.query("SELECT TS FROM DM_RT_TS").expect("select");
    let v = rs.first().unwrap().get_timestamp(0).expect("ts decode");
    assert!(
        v.starts_with("2024-06-15 10:30:00"),
        "packed DATETIME must decode as wall-clock text, got {v:?}"
    );
    let _ = c.execute("DROP TABLE DM_RT_TS");
}

/// Issue: zero-length cells are reported as NULL; Go treats only 0xFFFE as
/// NULL and an empty length as an empty (non-NULL) value (zq.go:1496-1505).
#[test]
fn empty_string_roundtrip_is_not_null() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_ES");
    c.execute("CREATE TABLE DM_RT_ES (S VARCHAR(10))").expect("create");
    c.execute("INSERT INTO DM_RT_ES VALUES ('')").expect("insert");

    let rs = c.query("SELECT S FROM DM_RT_ES").expect("select");
    let row = rs.first().unwrap();
    assert!(!row.is_null(0), "empty string must not be NULL");
    assert_eq!(row.get_str(0).unwrap_or_default(), "", "empty string decodes to empty text");
    let _ = c.execute("DROP TABLE DM_RT_ES");
}

/// Issue: row accessors are type-blind — get_str on an INT column
/// reinterprets the raw bytes instead of converting (Go raises
/// ECGO_DATA_CONVERTION_ERROR, i.go:125-143).
#[test]
fn cross_type_access_is_a_conversion_error_not_garbage() {
    let Some(mut c) = gated() else { return };
    let rs = c.query("SELECT 12345 AS N FROM DUAL").expect("select");
    let row = rs.first().unwrap();
    match row.get_str(0) {
        Ok(s) => assert_eq!(s, "12345", "INT must convert to its textual form, not raw bytes"),
        Err(e) => panic!("INT->str must convert or raise a typed conversion error, got {e}"),
    }
}

/// Issue: substitute_params renders f64::NaN as a bare `NaN` identifier →
/// server error -2120 无效的变量名 (probed live at HEAD).
#[test]
fn nan_double_param_does_not_emit_bare_nan_literal() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_NAN");
    c.execute("CREATE TABLE DM_RT_NAN (D DOUBLE)").expect("create");
    let nan = f64::NAN;
    let r = c.execute_with_params(
        "INSERT INTO DM_RT_NAN VALUES (?)",
        &[&nan],
    );
    // Either it succeeds (encoded as a proper DOUBLE literal/value) or fails
    // with a clean type error — but never with -2120 无效的变量名[NaN].
    if let Err(e) = r {
        assert!(
            !format!("{e}").contains("无效的变量名"),
            "NaN must not be substituted as a bare identifier: {e}"
        );
    }
    let _ = c.execute("DROP TABLE DM_RT_NAN");
}

/// Issue: BLOB round-trip — insert succeeds but readback fails
/// (probe: DecodeError "column 1 is NULL or out of range").
#[test]
fn blob_roundtrip_returns_inserted_bytes() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_BLOB");
    c.execute("CREATE TABLE DM_RT_BLOB (B BLOB)").expect("create");
    let data: Vec<u8> = vec![0x00, 0x01, 0xFF, 0xAB, 0x27];
    c.execute_with_params("INSERT INTO DM_RT_BLOB VALUES (?)", &[&data])
        .expect("insert blob");

    let rs = c.query("SELECT B FROM DM_RT_BLOB").expect("select");
    let got = rs.first().unwrap().get_bytes(0).expect("blob readback");
    assert_eq!(got, data, "BLOB round-trip must return the inserted bytes");
    let _ = c.execute("DROP TABLE DM_RT_BLOB");
}

/// Issue: any failing DML inside a user transaction triggers a client-side
/// rollback of the WHOLE transaction and flips auto_commit back on
/// (dameng/src/client.rs do_prepare_execute error path). Go only propagates
/// the statement error (zq.go:706-708).
#[test]
fn dml_error_inside_transaction_does_not_rollback_user_work() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_TXN");
    c.execute("CREATE TABLE DM_RT_TXN (ID INT PRIMARY KEY)").expect("create");

    c.begin().expect("begin");
    c.execute("INSERT INTO DM_RT_TXN VALUES (1)").expect("insert 1");
    // Constraint violation on the second row — statement must fail but the
    // first row must survive commit.
    let dup = c.execute("INSERT INTO DM_RT_TXN VALUES (1)");
    assert!(dup.is_err(), "duplicate insert must fail");
    c.commit().expect("commit");

    let rs = c.query("SELECT COUNT(*) FROM DM_RT_TXN").expect("count");
    let n = rs.first().unwrap().get_i32(0).expect("count value");
    assert_eq!(n, 1, "statement error must not roll back the user's transaction");
    let _ = c.execute("DROP TABLE DM_RT_TXN");
}

/// Sanity gate for the suite itself: the happy path must keep working.
#[test]
fn smoke_insert_update_select_roundtrip() {
    let Some(mut c) = gated() else { return };
    let _ = c.execute("DROP TABLE DM_RT_SMOKE");
    c.execute("CREATE TABLE DM_RT_SMOKE (ID INT, NAME VARCHAR(20))").expect("create");
    c.execute("INSERT INTO DM_RT_SMOKE VALUES (1, 'ok')").expect("insert");
    let n = c.execute("UPDATE DM_RT_SMOKE SET NAME = 'ok2' WHERE ID = 1").expect("update");
    assert_eq!(n, 1, "UPDATE must report 1 affected row (sync client)");
    let rs = c.query("SELECT NAME FROM DM_RT_SMOKE").expect("select");
    let row = rs.first().unwrap();
    assert_eq!(row.get_str(0).unwrap(), "ok2");
    let _ = c.execute("DROP TABLE DM_RT_SMOKE");
}

/// Every test leaves no tables behind even on failure paths above is not
/// guaranteed; this cleaner runs last alphabetically-ish — kept explicit.
#[test]
fn cleanup_leftover_tables() {
    let Some(mut c) = gated() else { return };
    for t in ["DM_RT_DEC", "DM_RT_TS", "DM_RT_ES", "DM_RT_NAN", "DM_RT_BLOB", "DM_RT_TXN", "DM_RT_SMOKE"] {
        let _ = c.execute(&format!("DROP TABLE {t}"));
    }
    let _ = Duration::from_secs(0); // silence unused-import lint if any
}
