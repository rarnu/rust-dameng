//! Verify P1-5 lastInsertId / P1-7 isolation / P1-8 Transaction (live).
use tokio_dameng::Client;
use dameng_protocol::message::isolation::IsolationLevel;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let port: u16 = std::env::var("DM_PORT").unwrap_or_else(|_| "5236".into()).parse().unwrap_or(5236);
    let mut c = Client::new("127.0.0.1", port);
    c.connect("SYSDBA", &std::env::var("DM_PASS").unwrap_or_else(|_| "SYSDBA001".into())).await?;

    // P1-5: lastInsertId via IDENTITY
    let _ = c.execute("DROP TABLE T_NEW_FEAT").await;
    c.execute("CREATE TABLE T_NEW_FEAT (ID INT IDENTITY(1,1) PRIMARY KEY, NAME VARCHAR(20))").await?;
    c.execute("SET IDENTITY_INSERT T_NEW_FEAT OFF").await.ok();
    c.execute("INSERT INTO T_NEW_FEAT (NAME) VALUES ('a')").await?;
    c.execute("INSERT INTO T_NEW_FEAT (NAME) VALUES ('b')").await?;
    println!("[P1-5] last_insert_id after 2 inserts = {} (expect 2)", c.last_insert_id);

    // P1-7: transaction_with_isolation
    let mut tx = c.transaction_with_isolation(IsolationLevel::ReadCommitted).await?;
    tx.execute("INSERT INTO T_NEW_FEAT (NAME) VALUES ('tx')").await?;
    tx.commit().await?;
    println!("[P1-7/8] transaction committed, last_insert_id={}", c.last_insert_id);

    // P1-8: explicit rollback (tokio Drop cannot await a ROLLBACK — an
    // uncommitted transaction stays open; pool checkout resets it).
    {
        let mut tx = c.transaction().await?;
        tx.execute("INSERT INTO T_NEW_FEAT (NAME) VALUES ('rolled-back')").await?;
        tx.rollback().await?;
    }
    let rs = c.query("SELECT COUNT(*) FROM T_NEW_FEAT").await?;
    println!("[P1-8] rows after explicit rollback = {} (expect 3)", rs.first().unwrap().get_i32(0).unwrap());

    c.execute("DROP TABLE T_NEW_FEAT").await?;
    Ok(())
}

