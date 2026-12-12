//! LOB layer end-to-end probe: in-row vs off-row (locator), read_lob, long SQL.
//! type_code/binding notes:
//!   - sync substitution path CANNOT bind BLOB columns (hex literal → -6105)
//!   - VARBINARY via hex literal works
//!   - CLOB via quoted string works
use dameng::Client;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut c = Client::new("127.0.0.1", 5236);
    c.connect("SYSDBA", &std::env::var("DM_PASS").unwrap_or_else(|_| "SYSDBA001".into()))?;

    let _ = c.execute("DROP TABLE T_LOB_PROBE");
    c.execute("CREATE TABLE T_LOB_PROBE (ID INT, VB VARBINARY(8188), C CLOB)")?;
    println!("[create] ok");

    // VARBINARY via substitution (hex literal)
    let small: Vec<u8> = (0..100u8).collect();
    let r = c.execute_with_params("INSERT INTO T_LOB_PROBE VALUES (1, ?, NULL)", &[&small]);
    println!("[varbinary-in] {:?}", r.map(|_| "ok").map_err(|e| format!("{}", e)));

    // CLOB 3000 chars (off-row)
    let zh: String = "中文测试".repeat(750);
    let r = c.execute_with_params("INSERT INTO T_LOB_PROBE VALUES (2, NULL, ?)", &[&zh]);
    println!("[clob-3000-in] {:?}", r.map(|_| "ok").map_err(|e| format!("{}", e)));

    // read VARBINARY back
    let rs = c.query("SELECT VB FROM T_LOB_PROBE WHERE ID = 1")?;
    let row = rs.first().unwrap();
    match row.get_bytes(0) {
        Ok(v) => println!("[varbinary-out] len={} match={}", v.len(), v == small),
        Err(e) => println!("[varbinary-out] error: {}", e),
    }

    // read CLOB back: cell shape (in-row head vs locator)
    let rs = c.query("SELECT C FROM T_LOB_PROBE WHERE ID = 2")?;
    let row = rs.first().unwrap();
    match row.get_bytes(0) {
        Ok(v) => {
            println!("[clob-cell] len={} flag={:?}", v.len(), v.first().copied());
            if v.first() == Some(&0x01) {
                let dlen = i32::from_le_bytes(v[9..13].try_into().unwrap()) as usize;
                println!("[clob-cell] in-row head, payload len={}", dlen);
            } else if v.first() == Some(&0x02) {
                println!("[clob-cell] OUT-ROW locator — get_str will not resolve it");
            }
        }
        Err(e) => println!("[clob-cell] error: {}", e),
    }
    match row.get_str(0) {
        Ok(s) => println!("[clob-get_str] len={} head={:?}", s.len(), s.chars().take(4).collect::<Vec<_>>()),
        Err(e) => println!("[clob-get_str] error: {}", e),
    }

    // long SQL: 40KB string literal on the healthy session first
    let long = "A".repeat(40_000);
    let r = c.execute_with_params("INSERT INTO T_LOB_PROBE VALUES (3, NULL, ?)", &[&long]);
    println!("[long-sql-40KB] {:?}", r.map(|_| "ok").map_err(|e| format!("{}", e)));
    let rs = c.query("SELECT LENGTH(C) FROM T_LOB_PROBE WHERE ID = 3")?;
    println!("[long-sql-40KB] server length={:?}", rs.first().unwrap().get_i32(0));
    c.close()?;

    // LOBREAD protocol path (read_lob) on a FRESH connection (it kills the session)
    let mut c2 = Client::new("127.0.0.1", 5236);
    c2.connect("SYSDBA", &std::env::var("DM_PASS").unwrap_or_else(|_| "SYSDBA001".into()))?;
    let rs = c2.query("SELECT C FROM T_LOB_PROBE WHERE ID = 2")?;
    let cell = rs.first().unwrap().get_bytes(0).unwrap_or_default();
    if cell.first() == Some(&0x02) {
        use dameng_types::LobLocator;
        let loc = LobLocator::from_nblob_head(cell, true);
        match c2.read_lob(&loc) {
            Ok(data) => println!(
                "[read_lob] bytes={} utf8_head={:?}",
                data.len(),
                String::from_utf8_lossy(&data[..data.len().min(12)])
            ),
            Err(e) => println!("[read_lob] error: {} (session now broken: {})", e, {
                let _ = c2.query("SELECT 1 FROM DUAL");
                c2.query("SELECT 1 FROM DUAL").is_err()
            }),
        }
    }
    let _ = c2.execute("DROP TABLE T_LOB_PROBE");
    Ok(())
}
