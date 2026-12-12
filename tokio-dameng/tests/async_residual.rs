//! Async client (tokio-dameng) residual-issue tests against a live server.
//!
//!   DM_TEST=1 DM_PASS=SYSDBA001 cargo test -p tokio-dameng --test async_residual
//!
//! Skips silently when DM_TEST is unset.

use tokio_dameng::{Client, Pool, PoolConfig};

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

async fn connect() -> Result<Client, Box<dyn std::error::Error>> {
    let mut c = Client::new(&env("DM_HOST", "127.0.0.1"), env("DM_PORT", "5236").parse().unwrap_or(5236));
    c.connect(&env("DM_USER", "SYSDBA"), &env("DM_PASS", "SYSDBA001")).await?;
    Ok(c)
}

fn gated_rt() -> Option<tokio::runtime::Runtime> {
    if std::env::var("DM_TEST").is_err() {
        eprintln!("skip: DM_TEST not set");
        return None;
    }
    Some(tokio::runtime::Runtime::new().expect("rt"))
}

/// Issue: async read_exec_response returns ResultSet::new() for the empty-ACK
/// DML response and drops frame.update_count (header bytes 24-31), so
/// execute() always reports 0 affected rows although the server applied them
/// (sync reads the same field correctly).
#[test]
fn async_execute_returns_affected_rows() {
    let Some(rt) = gated_rt() else { return };
    rt.block_on(async move {
        let mut c = connect().await.expect("connect");
        let _ = c.execute("DROP TABLE DM_RT_ASYNC").await;
        c.execute("CREATE TABLE DM_RT_ASYNC (ID INT)").await.expect("create");

        let n = c.execute("INSERT INTO DM_RT_ASYNC VALUES (1)").await.expect("insert");
        assert_eq!(n, 1, "INSERT must report 1 affected row");

        let n = c
            .execute("UPDATE DM_RT_ASYNC SET ID = 2 WHERE ID = 1")
            .await
            .expect("update");
        assert_eq!(n, 1, "UPDATE must report 1 affected row");

        let n = c.execute("DELETE FROM DM_RT_ASYNC").await.expect("delete");
        assert_eq!(n, 1, "DELETE must report 1 affected row");

        let _ = c.execute("DROP TABLE DM_RT_ASYNC").await;
    });
}

/// Same field loss through the parameterized path.
#[test]
fn async_execute_with_params_returns_affected_rows() {
    let Some(rt) = gated_rt() else { return };
    rt.block_on(async move {
        let mut c = connect().await.expect("connect");
        let _ = c.execute("DROP TABLE DM_RT_APAR").await;
        c.execute("CREATE TABLE DM_RT_APAR (ID INT, NAME VARCHAR(20))").await.expect("create");

        let id = 7i32;
        let name = "async-param";
        let n = c
            .execute_with_params("INSERT INTO DM_RT_APAR VALUES (?, ?)", &[&id, &name])
            .await
            .expect("insert");
        assert_eq!(n, 1, "parameterized INSERT must report 1 affected row");

        let _ = c.execute("DROP TABLE DM_RT_APAR").await;
    });
}

/// Issue: async error text is decoded with String::from_utf8_lossy although
/// the session encoding is GB18030 on this server — Chinese error text
/// arrives as U+FFFD mojibake (sync uses decode_error_msg).
/// Trigger: primary-key violation, whose message is Chinese and deterministic.
#[test]
fn async_error_text_is_decoded_with_server_encoding() {
    let Some(rt) = gated_rt() else { return };
    rt.block_on(async move {
        let mut c = connect().await.expect("connect");
        let _ = c.execute("DROP TABLE DM_RT_ERR2").await;
        c.execute("CREATE TABLE DM_RT_ERR2 (ID INT PRIMARY KEY)").await.expect("create");
        c.execute("INSERT INTO DM_RT_ERR2 VALUES (1)").await.expect("first insert");
        let r = c.execute("INSERT INTO DM_RT_ERR2 VALUES (1)").await;
        let err = r.expect_err("duplicate primary key must fail");
        let msg = format!("{err}");
        assert!(
            !msg.contains('\u{FFFD}'),
            "server error text must be decoded with the session encoding, got {msg:?}"
        );
        let _ = c.execute("DROP TABLE DM_RT_ERR2").await;
    });
}

/// Issue: the pool hands out connections with open transactions and never
/// resets auto_commit on release (pool.rs Drop pushes the client back as-is).
/// Observable: a dropped PooledConnection leaks an uncommitted INSERT, and
/// the next borrower's COMMIT lands the previous user's work.
#[test]
fn pool_release_resets_uncommitted_transaction_state() {
    let Some(rt) = gated_rt() else { return };
    rt.block_on(async move {
        let pool = Pool::new(
            &env("DM_HOST", "127.0.0.1"),
            env("DM_PORT", "5236").parse().unwrap_or(5236),
            &env("DM_USER", "SYSDBA"),
            &env("DM_PASS", "SYSDBA001"),
            PoolConfig {
                min_idle: 0,
                max_size: 2,
                wait_timeout: std::time::Duration::from_secs(5),
                ..Default::default()
            },
        );

        let _ = pool.get().await.unwrap().execute("DROP TABLE DM_RT_POOL").await;
        pool.get()
            .await
            .unwrap()
            .execute("CREATE TABLE DM_RT_POOL (ID INT)")
            .await
            .expect("create");

        // Borrower 1 opens a transaction, inserts, and drops the connection
        // WITHOUT committing.
        {
            let mut c1 = pool.get().await.expect("c1");
            c1.begin().await.expect("begin");
            c1.execute("INSERT INTO DM_RT_POOL VALUES (1)").await.expect("insert");
            // dropped without commit
        }

        // Borrower 2 gets (the same) connection, does plain auto-commit work.
        let mut c2 = pool.get().await.expect("c2");
        c2.execute("INSERT INTO DM_RT_POOL VALUES (2)").await.expect("insert b");
        c2.commit().await.expect("commit b");
        drop(c2);

        // Server-side truth via a fresh, un-pooled client.
        let mut raw = connect().await.expect("raw");
        let rs = raw.query("SELECT COUNT(*) FROM DM_RT_POOL").await.expect("count");
        let n = rs.first().unwrap().get_i32(0).expect("n");
        // Correct pool semantics: borrower 1's open transaction is rolled back
        // on release, so only borrower 2's committed row survives. With the
        // current leak, borrower 2's commit also lands borrower 1's row (n=2).
        assert_eq!(n, 1, "uncommitted work of a dropped borrower must not leak");

        let _ = raw.execute("DROP TABLE DM_RT_POOL").await;
    });
}

#[test]
fn async_smoke_query_roundtrip() {
    let Some(rt) = gated_rt() else { return };
    rt.block_on(async move {
        let mut c = connect().await.expect("connect");
        let rs = c.query("SELECT 1 FROM DUAL").await.expect("select");
        assert_eq!(rs.first().unwrap().get_i32(0).unwrap(), 1);
    });
}
