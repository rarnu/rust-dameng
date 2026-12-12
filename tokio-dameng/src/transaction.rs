//! Async transaction guard for tokio-dameng.
//!
//! `Transaction` borrows the client for the duration of a transaction.
//! Unlike the sync crate, `Drop` cannot await a ROLLBACK — a transaction
//! dropped without commit stays open on the server; the connection is
//! flagged (`in_trx`) so a pool checkout rolls it back (and for direct
//! client use the next `begin()`/operation inherits the open transaction —
//! always call `commit()`/`rollback()` explicitly).

use crate::client::Client;
use crate::error::Result;
use crate::row::ResultSet;
use dameng_protocol::message::isolation::IsolationLevel;
use dameng_types::ToDmValue;

pub struct Transaction<'a> {
    client: &'a mut Client,
    finished: bool,
    prev_auto_commit: bool,
}

impl<'a> Transaction<'a> {
    /// Commit the transaction, consuming `self`.
    pub async fn commit(mut self) -> Result<()> {
        self.finish_inner(true).await
    }

    /// Roll back the transaction, consuming `self`.
    pub async fn rollback(mut self) -> Result<()> {
        self.finish_inner(false).await
    }

    /// Execute a DML statement within the transaction. Returns affected rows.
    pub async fn execute(&mut self, sql: &str) -> Result<u64> {
        self.client.execute(sql).await
    }

    /// Execute DML with dynamic parameters within the transaction.
    pub async fn execute_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn ToDmValue],
    ) -> Result<u64> {
        self.client.execute_with_params(sql, params).await
    }

    /// Execute a SELECT query within the transaction.
    pub async fn query(&mut self, sql: &str) -> Result<ResultSet> {
        self.client.query(sql).await
    }

    /// Execute a SELECT query with dynamic parameters within the transaction.
    pub async fn query_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn ToDmValue],
    ) -> Result<ResultSet> {
        self.client.query_with_params(sql, params).await
    }

    /// Auto-increment/identity value produced inside this transaction, if any.
    pub fn last_insert_id(&self) -> i64 {
        self.client.last_insert_id
    }

    async fn finish_inner(&mut self, commit: bool) -> Result<()> {
        if commit {
            self.client.commit().await?;
        } else {
            self.client.rollback().await?;
        }
        self.client.auto_commit = self.prev_auto_commit;
        self.client.in_trx = false;
        self.finished = true;
        Ok(())
    }
}

impl Client {
    /// Begin a new transaction, returning a `Transaction` guard.
    pub async fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.begin().await?;
        self.in_trx = true;
        Ok(Transaction {
            client: self,
            finished: false,
            prev_auto_commit: true, // begin() flipped auto_commit to false
        })
    }

    /// Begin a transaction at the requested isolation level.
    /// Sends SET_ISOLATION (message 52) first — the session keeps the level
    /// afterwards (Go beginTx semantics, m.go:367-384).
    pub async fn transaction_with_isolation(
        &mut self,
        level: IsolationLevel,
    ) -> Result<Transaction<'_>> {
        self.set_isolation(level).await?;
        self.transaction().await
    }
}
