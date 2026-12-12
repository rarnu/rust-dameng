//! Probe: session-encoding source. SELECT Chinese text inserted via disql.
use dameng::Client;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("DM_PORT").unwrap_or_else(|_| "5236".into()).parse().unwrap_or(5236);
    let mut c = Client::new("127.0.0.1", port);
    c.connect("SYSDBA", &std::env::var("DM_PASS").unwrap_or_else(|_| "SYSDBA001".into()))?;
    println!("session encoding: {:?}", c.server_encoding);
    // Round-trip THROUGH THE DRIVER (session declared UTF-8):
    let _ = c.execute("DROP TABLE T_DRV_UTF8");
    c.execute("CREATE TABLE T_DRV_UTF8 (S VARCHAR(50))")?;
    let zh = "中文测试数据";
    let n = c.execute_with_params("INSERT INTO T_DRV_UTF8 VALUES (?)", &[&zh])?;
    println!("inserted affected={}", n);
    let rs = c.query("SELECT S FROM T_DRV_UTF8")?;
    let row = rs.first().unwrap();
    match row.get_str(0) {
        Ok(s) => println!("driver round-trip: {:?}", s),
        Err(e) => println!("decode error: {}", e),
    }
    let rs2 = c.query("SELECT LENGTH(S) FROM T_DRV_UTF8")?;
    println!("server-side char length: {:?}", rs2.first().unwrap().get_i32(0));
    // And the disql-inserted row (what the table T_UTF8 actually stores):
    let rs3 = c.query("SELECT LENGTH(S) FROM T_UTF8")?;
    println!("disql-inserted row char length (server truth): {:?}", rs3.first().unwrap().get_i32(0));
    Ok(())
}
