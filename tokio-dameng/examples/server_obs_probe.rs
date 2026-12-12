//! Server-side observability probe: run driver operations that misbehave,
//! hold the process open so DM system views (V$SQL_HISTORY / V$TRX / V$LOCK)
//! can be inspected from disql while the damage is live.
//!
//! Phase A: async execute() UPDATE — driver reports affected=0.
//! Phase B: pool borrower opens a transaction, inserts, drops the connection
//!          WITHOUT commit — leaked open trx holding a row lock.
//!
//! While this process sleeps, run from disql:
//!   SELECT SESS_ID, TOP_SQL_TEXT, AFFECTED_ROWS, IS_ERR FROM V$SQL_HISTORY
//!     WHERE TOP_SQL_TEXT LIKE '%DM_OBS%' ORDER BY START_TIME DESC;
//!   SELECT * FROM V$TRX;
//!   SELECT * FROM DM_OBS WHERE ID = 2 FOR UPDATE NOWAIT;  -- expect lock error

use std::time::Duration;
use tokio_dameng::{Client, Pool, PoolConfig};

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

async fn connect() -> Client {
    let mut c = Client::new(
        &env("DM_HOST", "127.0.0.1"),
        env("DM_PORT", "5236").parse().unwrap_or(5236),
    );
    c.connect(&env("DM_USER", "SYSDBA"), &env("DM_PASS", "SYSDBA001"))
        .await
        .expect("connect");
    c
}

#[tokio::main]
async fn main() {
    // ---- Phase A: affected-rows misreport ----
    let mut c = connect().await;
    let _ = c.execute("DROP TABLE DM_OBS").await;
    c.execute("CREATE TABLE DM_OBS (ID INT PRIMARY KEY, V INT)")
        .await
        .expect("create");

    let ins = c.execute("INSERT INTO DM_OBS VALUES (1, 10)").await.expect("insert");
    let upd = c
        .execute("UPDATE DM_OBS SET V = 11 WHERE ID = 1")
        .await
        .expect("update");
    println!("[A] driver-reported affected: insert={} update={}  <- server truth is 1/1", ins, upd);
    drop(c);

    // ---- Phase B: pool leaks an open transaction with a row lock ----
    let pool = Pool::new(
        &env("DM_HOST", "127.0.0.1"),
        env("DM_PORT", "5236").parse().unwrap_or(5236),
        &env("DM_USER", "SYSDBA"),
        &env("DM_PASS", "SYSDBA001"),
        PoolConfig {
            min_idle: 0,
            max_size: 2,
            wait_timeout: Duration::from_secs(5),
            ..Default::default()
        },
    );
    {
        let mut pc = pool.get().await.expect("borrow");
        pc.begin().await.expect("begin");
        pc.execute("INSERT INTO DM_OBS VALUES (2, 20)")
            .await
            .expect("uncommitted insert");
        // dropped WITHOUT commit — trx + row lock stay open server-side
    }
    println!("[B] uncommitted INSERT (2,20) done via dropped pool connection");
    println!("[B] observation window: 60s — inspect V$SQL_HISTORY / V$TRX / lock NOWAIT now");

    tokio::time::sleep(Duration::from_secs(60)).await;

    // cleanup: checkout triggers the pool reset (rollback of the leaked trx),
    // then verify server-side what survived.
    {
        let mut pc = pool.get().await.expect("borrow2");
        pc.commit().await.expect("commit");
    }
    let mut c = connect().await;
    let rs = c.query("SELECT COUNT(*) FROM DM_OBS").await.expect("count");
    let n = rs.first().unwrap().get_i32(0).unwrap_or(-1);
    println!("[C] surviving rows after checkout-reset (1 = leaked trx rolled back, 2 = leaked): {}", n);
    let _ = c.execute("DROP TABLE DM_OBS").await;
    println!("[done] cleaned up");
}
