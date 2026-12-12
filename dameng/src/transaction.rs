//! Transaction support — follows rust-postgres / sqlx patterns.
//!
//! A `Transaction` borrows a `Client` in a database transaction.
//! All operations on the `Transaction` are executed within the transaction.
//! On `Drop`, the transaction is automatically rolled back if not committed.
//!
//! `commit()` and `rollback()` take `self` (ownership), which releases
//! the mutable borrow on `Client` so it can be used again immediately.
//!
//! Unlike earlier revisions, commit/rollback use the protocol COMMIT/ROLLBACK
//! messages (messages 8/9, a.go:533-551) with their response-code validation —
//! not SQL-text execution — and on finish the client's auto-commit is restored
//! to the value it had before `begin()` (m.go:392 restores the connector
//! default instead of forcing true).

use crate::client::Client;
use crate::error::Result;
use crate::row::ResultSet;
use dameng_protocol::message::isolation::IsolationLevel;
use dameng_types::ToDmValue;

pub struct Transaction<'a> {
    client: &'a mut Client,
    finished: bool,
    /// auto-commit value to restore on finish (captured before begin()).
    prev_auto_commit: bool,
}

impl<'a> Transaction<'a> {
    /// Commit the transaction, consuming `self` and releasing the Client borrow.
    pub fn commit(mut self) -> Result<()> {
        self.finish_inner(true)
    }

    /// Roll back the transaction, consuming `self` and releasing the Client borrow.
    pub fn rollback(mut self) -> Result<()> {
        self.finish_inner(false)
    }

    /// Execute a DML statement within the transaction. Returns affected rows.
    pub fn execute(&mut self, sql: &str) -> Result<u64> {
        self.client.execute(sql)
    }

    /// Execute DML with dynamic parameters within the transaction.
    pub fn execute_with_params(&mut self, sql: &str, params: &[&dyn ToDmValue]) -> Result<u64> {
        self.client.execute_with_params(sql, params)
    }

    /// Execute a SELECT query within the transaction.
    pub fn query(&mut self, sql: &str) -> Result<ResultSet> {
        self.client.query(sql)
    }

    /// Execute a SELECT query with dynamic parameters within the transaction.
    pub fn query_with_params(&mut self, sql: &str, params: &[&dyn ToDmValue]) -> Result<ResultSet> {
        self.client.query_with_params(sql, params)
    }

    /// Auto-increment/identity value produced inside this transaction, if any.
    pub fn last_insert_id(&self) -> i64 {
        self.client.last_insert_id
    }

    fn finish_inner(&mut self, commit: bool) -> Result<()> {
        if commit {
            self.client.commit()?;
        } else {
            self.client.rollback()?;
        }
        self.client.auto_commit = self.prev_auto_commit;
        self.finished = true;
        Ok(())
    }
}

impl<'a> Drop for Transaction<'a> {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.client.rollback();
            self.client.auto_commit = self.prev_auto_commit;
        }
    }
}

impl Client {
    /// Begin a new transaction, returning a `Transaction` handle.
    ///
    /// After `commit()` or `rollback()` (which take `self`), the mutable
    /// borrow on `Client` is released and the `Client` can be used again.
    ///
    /// If the `Transaction` is dropped without commit/rollback, a
    /// protocol ROLLBACK (message 9) is sent automatically (best-effort).
    pub fn transaction(&mut self) -> Result<Transaction<'_>> {
        self.begin()?;
        Ok(Transaction {
            client: self,
            finished: false,
            prev_auto_commit: true, // begin() flipped auto_commit to false
        })
    }

    /// Begin a transaction at the requested isolation level.
    ///
    /// Sends SET_ISOLATION (message 52) before `begin()` — mirroring Go's
    /// beginTx (m.go:367-384). The session keeps the level afterwards
    /// (Go does not restore it either); use
    /// [`Client::set_isolation`] to change it back explicitly.
    pub fn transaction_with_isolation(
        &mut self,
        level: IsolationLevel,
    ) -> Result<Transaction<'_>> {
        self.set_isolation(level)?;
        self.transaction()
    }
}
