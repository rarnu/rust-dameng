//! Async client for connecting to Dameng database using tokio.

use std::pin::Pin;
use std::task::{Context, Poll};

use bytes::BytesMut;
use dameng_protocol::frame::{Frame, FRAME_HEADER_SIZE};
use dameng_protocol::message::*;
use dameng_types::encoding::{decode_from_server, ServerEncoding};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_native_tls::{TlsConnector, TlsStream as TokioTlsStream};

use crate::error::{Error, Result};
use crate::row::ResultSet;

/// Convert a `ToDmValue` reference into a `BindParam` suitable for the DM protocol.
fn to_bind_param(value: &dyn dameng_types::ToDmValue) -> dameng_protocol::message::BindParam {
    let dm_value = value.to_dm_value();
    match dm_value {
        dameng_types::DmValue::Int(i) => dameng_protocol::message::BindParam {
            type_name: "INT".to_string(),
            type_code: 7,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::BigInt(i) => dameng_protocol::message::BindParam {
            type_name: "BIGINT".to_string(),
            type_code: 8,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::SmallInt(i) => dameng_protocol::message::BindParam {
            type_name: "SMALLINT".to_string(),
            type_code: 6,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::TinyInt(i) => dameng_protocol::message::BindParam {
            type_name: "TINYINT".to_string(),
            type_code: 5,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::Float(f) => dameng_protocol::message::BindParam {
            type_name: "REAL".to_string(),
            type_code: 10,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(f.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::Double(d) => dameng_protocol::message::BindParam {
            type_name: "DOUBLE".to_string(),
            type_code: 11,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(d.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::Text(s) => dameng_protocol::message::BindParam {
            type_name: "VARCHAR".to_string(),
            type_code: 2,
            precision: s.len() as i32,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(s.into_bytes()),
        },
        dameng_types::DmValue::Bytea(b) => dameng_protocol::message::BindParam {
            type_name: "VARBINARY".to_string(),
            type_code: 18,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(b),
        },
        dameng_types::DmValue::Boolean(b) => dameng_protocol::message::BindParam {
            type_name: "BIT".to_string(),
            type_code: 3,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(vec![if b { 1 } else { 0 }]),
        },
        dameng_types::DmValue::Null => dameng_protocol::message::BindParam {
            type_name: "INT".to_string(),
            type_code: 7,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: None,
        },
        dameng_types::DmValue::Decimal(d) => dameng_protocol::message::BindParam {
            type_name: "DECIMAL".to_string(),
            type_code: 9,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(d.to_string().into_bytes()),
        },
        dameng_types::DmValue::LobLocator(loc) => dameng_protocol::message::BindParam {
            type_name: if loc.is_clob {
                "CLOB".to_string()
            } else {
                "BLOB".to_string()
            },
            type_code: if loc.is_clob { 19 } else { 12 },
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(loc.raw.to_vec()),
        },
        dameng_types::DmValue::Date(d) => dameng_protocol::message::BindParam {
            type_name: "DATE".to_string(),
            type_code: 14,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(d.format("%Y-%m-%d").to_string().into_bytes()),
        },
        dameng_types::DmValue::Time(t) => dameng_protocol::message::BindParam {
            type_name: "TIME".to_string(),
            type_code: 15,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(t.format("%H:%M:%S").to_string().into_bytes()),
        },
        dameng_types::DmValue::Timestamp(ts) => dameng_protocol::message::BindParam {
            type_name: "TIMESTAMP".to_string(),
            type_code: 16,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(ts.format("%Y-%m-%d %H:%M:%S").to_string().into_bytes()),
        },
        dameng_types::DmValue::Decimal(dec) => dameng_protocol::message::BindParam {
            type_name: "DECIMAL".to_string(),
            type_code: 9,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: Some(dec.to_string().into_bytes()),
        },
        _ => dameng_protocol::message::BindParam {
            type_name: "INT".to_string(),
            type_code: 7,
            precision: 0,
            scale: 0,
            direction: dameng_protocol::message::ParameterDirection::Input,
            value: None,
        },
    }
}
use dameng_protocol::Row;

/// A stream that can be either plain TCP or TLS-wrapped.
enum Stream {
    Tcp(TcpStream),
    Tls(TokioTlsStream<TcpStream>),
}

impl Stream {
    /// Force-close the socket so any blocked read fails immediately
    /// (mirrors the Go driver's context-cancel → connection destruction).
    async fn kill(&mut self) {
        match self {
            Stream::Tcp(s) => {
                use tokio::io::AsyncWriteExt;
                let _ = s.shutdown().await;
            }
            Stream::Tls(s) => {
                use tokio::io::AsyncWriteExt;
                let _ = s.shutdown().await;
            }
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tcp(s) => Pin::new(s).poll_read(cx, buf),
            Stream::Tls(s) => Pin::new(s).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        match self.get_mut() {
            Stream::Tcp(s) => Pin::new(s).poll_write(cx, buf),
            Stream::Tls(s) => Pin::new(s).poll_write(cx, buf),
        }
    }

    fn poll_flush(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tcp(s) => Pin::new(s).poll_flush(cx),
            Stream::Tls(s) => Pin::new(s).poll_flush(cx),
        }
    }

    fn poll_shutdown(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<std::io::Result<()>> {
        match self.get_mut() {
            Stream::Tcp(s) => Pin::new(s).poll_shutdown(cx),
            Stream::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Connected,
    Authenticating,
    Ready,
    Closed,
}

pub struct Client {
    stream: Option<Stream>,
    state: State,
    host: String,
    port: u16,
    handle: u32,
    challenge: Vec<u8>,
    pub(crate) auto_commit: bool,
    /// Server encoding (1=UTF-8, 2=GB18030).
    pub server_encoding: ServerEncoding,
    /// Whether the server supports the extended LOB format (NewLobFlag).
    new_lob_flag: bool,
    /// Transaction isolation level.
    pub isolation_level: dameng_protocol::message::isolation::IsolationLevel,
    /// True while a user transaction is open (after begin(), before
    /// commit/rollback) — pool release uses it to reset the session.
    pub(crate) in_trx: bool,
    /// Per-operation read deadline (Go context-cancel semantics: expiry kills
    /// the connection).
    pub read_timeout: std::time::Duration,
    /// Auto-increment/identity value from the most recent INSERT.
    pub last_insert_id: i64,
    /// Database timezone offset in minutes (LOGIN_RESPONSE header @40).
    pub db_timezone: i16,
    /// Negotiated protocol version (STARTUP_RESPONSE @48) — 8.1.2.x = 6.
    pub server_msg_version: u16,
    /// Server checksum mode (STARTUP_RESPONSE @45): 0 = XOR, 1 = CRC-32.
    pub server_crc_mode: u8,
    /// OUT-parameter raw values from the most recent CALL (header @32).
    pub(crate) last_out_params: Vec<Option<Vec<u8>>>,
    /// Per-row affected counts from the most recent batch execution.
    pub last_update_counts: Vec<i64>,
    /// Set by pool release when the connection was returned with an open
    /// transaction; Pool::get() rolls back + restores auto-commit on checkout.
    pub(crate) needs_reset: bool,
}

impl Client {
    pub fn new(host: &str, port: u16) -> Self {
        Self {
            stream: None,
            state: State::Closed,
            host: host.to_string(),
            port,
            handle: 0,
            challenge: vec![],
            auto_commit: true,
            server_encoding: ServerEncoding::Gb18030,
            new_lob_flag: false,
            isolation_level: dameng_protocol::message::isolation::IsolationLevel::ReadCommitted,
            last_insert_id: 0,
            db_timezone: 0,
            last_out_params: Vec::new(),
            server_msg_version: 0,
            server_crc_mode: 0,
            last_update_counts: Vec::new(),
            in_trx: false,
            needs_reset: false,
            read_timeout: std::time::Duration::from_secs(30),
        }
    }

    pub async fn connect(&mut self, username: &str, password: &str) -> Result<()> {
        self.connect_stream(false).await?;
        self.authenticate(username, password).await
    }

    /// Connect with SSL/TLS.
    pub async fn connect_ssl(&mut self, username: &str, password: &str) -> Result<()> {
        self.connect_stream(true).await?;
        self.authenticate(username, password).await
    }

    /// Establish the underlying TCP or TLS stream.
    async fn connect_stream(&mut self, use_ssl: bool) -> Result<()> {
        let addr = format!("{}:{}", self.host, self.port);
        let stream = TcpStream::connect(&addr).await?;
        stream.set_nodelay(true)?;

        if use_ssl {
            let native_connector = native_tls::TlsConnector::new()
                .map_err(|e| Error::ConnectionFailed(format!("TLS init failed: {}", e)))?;
            let connector = TlsConnector::from(native_connector);
            let tls_stream = connector
                .connect(&self.host, stream)
                .await
                .map_err(|e| Error::ConnectionFailed(format!("TLS handshake failed: {}", e)))?;
            self.stream = Some(Stream::Tls(tls_stream));
        } else {
            self.stream = Some(Stream::Tcp(stream));
        }
        Ok(())
    }

    /// Complete the authentication handshake after stream is established.
    async fn authenticate(&mut self, username: &str, password: &str) -> Result<()> {
        self.send_startup().await?;
        let (resp, startup_encoding) = self.read_startup_response().await?;
        self.challenge = resp.challenge.to_vec();
        self.state = State::Authenticating;

        self.send_login(username, password).await?;
        let (login_resp, _area) = self.read_login_response().await?;
        // Session encoding comes from the STARTUP response, not the login one.
        self.server_encoding = startup_encoding;
        self.db_timezone = login_resp.db_timezone;
        if !login_resp.username.is_empty() {
            self.state = State::Ready;
            log::info!("Connected to Dameng as {} on {}", login_resp.username, login_resp.server_name);
            Ok(())
        } else {
            Err(Error::AuthFailed(format!("login failed for {}", username)))
        }
    }

    /// Connect using a ConnectOptions configuration struct (async).
    pub async fn connect_with(opts: &crate::config::ConnectOptions) -> Result<Self> {
        let mut client = Self::new(&opts.host, opts.port);
        client.auto_commit = opts.auto_commit;
        client.isolation_level = opts.isolation_level;

        if opts.ssl {
            client.connect_ssl(&opts.username, &opts.password).await?;
        } else {
            client.connect(&opts.username, &opts.password).await?;
        }
        Ok(client)
    }

    /// Connect using a DSN string (async).
    ///
    /// DSN format: `dm://username:password@host:port/schema?param1=value1&param2=value2`
    pub async fn connect_from_dsn(dsn: &str) -> Result<Self> {
        let opts = crate::config::ConnectOptions::from_dsn(dsn)?;
        Self::connect_with(&opts).await
    }

    async fn send_startup(&mut self) -> Result<()> {
        let msg = StartupMessage::new();
        let payload = msg.encode_payload();
        let frame_data = build_message(STARTUP, 0, &payload);
        self.write_all(&frame_data).await?;
        Ok(())
    }

    async fn read_startup_response(&mut self) -> Result<(StartupResponse, ServerEncoding)> {
        let (frame, payload) = self.read_message().await?;
        if frame.msg_type != STARTUP_RESPONSE && frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected STARTUP_RESPONSE or ACK got msg_type={}",
                frame.msg_type
            )));
        }
        let resp = StartupResponse::from_wire(&frame.header_area, &payload, frame.response_code)
            .map_err(|e| Error::Protocol(e))?;
        // Session encoding: server-declared value in the STARTUP_RESPONSE
        // header @28 (authoritative, zq.go:2771) — not a login payload byte.
        self.server_msg_version = resp.msg_version;
        self.server_crc_mode = resp.crc_mode;
        Ok((resp, ServerEncoding::from_protocol_value(frame.server_encoding)))
    }

    async fn send_login(&mut self, username: &str, password: &str) -> Result<()> {
        let login = LoginMessage::new(username, password, &self.host);
        let client_tz: i16 = (chrono::Local::now().offset().local_minus_utc() / 60) as i16;
        let frame_data = login.encode_frame(&self.challenge, self.isolation_level, client_tz);
        self.write_all(&frame_data).await?;
        Ok(())
    }

    async fn read_login_response(&mut self) -> Result<(LoginResponse, [u8; 44])> {
        let (frame, payload) = self.read_message().await?;
        if frame.msg_type != LOGIN_RESPONSE && frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected LOGIN_RESPONSE got msg_type={}",
                frame.msg_type
            )));
        }
        // DbTimezone: header @40 i16 (minutes) — zq.go:2143 Dm_build_450.
        let db_tz = i16::from_le_bytes([frame.header_area[20], frame.header_area[21]]);
        let resp = LoginResponse::from_bytes_with_tz(&payload, db_tz)
            .map_err(|e| Error::Protocol(e))?;
        Ok((resp, frame.header_area))
    }

    /// Begin a new transaction by first committing any pending changes,
    /// then disabling auto-commit on the client side.
    pub async fn begin(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        self.auto_commit = false;
        self.in_trx = true;
        Ok(())
    }

    /// Allocate a new statement handle from the server.
    pub async fn allocate_statement(&mut self) -> Result<u32> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let alloc = StatementAllocateMessage::new();
        let payload = alloc.encode_payload();
        self.write_all(&build_message(STATEMENT_PREPARE, 0, &payload)).await?;
        let (frame, resp_payload) = self.read_message().await?;
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "allocate statement failed: code={}",
                frame.response_code
            )));
        }
        StatementAllocateMessage::parse_response(&resp_payload)
            .map_err(|e| Error::Protocol(e))
    }

    /// Free a statement handle.
    pub async fn free_statement(&mut self, stmt_id: u32) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let free = StatementFreeMessage::new(stmt_id);
        let payload = free.encode_payload();
        self.write_all(&build_message(STATEMENT_FREE, 0, &payload)).await?;
        let (frame, _) = self.read_message().await?;
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "free statement {} failed: code={}",
                stmt_id, frame.response_code
            )));
        }
        Ok(())
    }

    /// Prepare a SQL statement on the server.
    pub async fn prepare(&mut self, stmt_id: u32, sql: &str) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let ready_frame = Frame::new(READY, 0, 0);
        self.write_all(&ready_frame.encode()).await?;
        self.read_message().await?;

        let exec = ExecMessage::new(sql, 0);
        let exec_payload = exec.encode_payload();
        self.write_all(&build_message(EXEC, stmt_id, &exec_payload)).await?;
        let (frame, _) = self.read_message().await?;
        if frame.response_code < 0 {
            return Err(Error::QueryFailed(format!(
                "prepare failed: code={}",
                frame.response_code
            )));
        }
        Ok(())
    }

    /// Execute a SQL statement with dynamic parameters and return the number of affected rows.
    ///
    /// For DML: INSERT, UPDATE, DELETE, CREATE, DROP, etc.
    /// Auto-commits if `auto_commit` is enabled.
    ///
    /// # SQLx-style usage
    ///
    /// ```ignore
    /// let name = "Alice";
    /// let data = b"payload";
    /// let affected = client.execute_with_params(
    ///     "INSERT INTO person (name, data) VALUES (?, ?)",
    ///     &[&name, &data],
    /// ).await?;
    /// ```
    pub async fn execute_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn dameng_types::ToDmValue],
    ) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let bind_params: Vec<dameng_protocol::message::BindParam> = params
            .iter()
            .map(|p| to_bind_param(*p))
            .collect();

        self.do_execute_dml_with_params(&bind_params, sql).await
    }

    /// Execute a SQL SELECT query with dynamic parameters and return the result set.
    ///
    /// For SELECT statements only. Does NOT auto-commit.
    ///
    /// # SQLx-style usage
    ///
    /// ```ignore
    /// let id: i32 = 1;
    /// let age: i32 = 18;
    /// let rows = client.query_with_params(
    ///     "SELECT * FROM person WHERE id > ? AND age > ?",
    ///     &[&id, &age],
    /// ).await?;
    /// ```
    pub async fn query_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn dameng_types::ToDmValue],
    ) -> Result<ResultSet> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let bind_params: Vec<dameng_protocol::message::BindParam> = params
            .iter()
            .map(|p| to_bind_param(*p))
            .collect();

        self.do_query_with_params(&bind_params, sql).await
    }

    /// Execute DML (non-SELECT) with bound params — always commits if auto_commit.
    async fn do_execute_dml_with_params(
        &mut self,
        params: &[dameng_protocol::message::BindParam],
        sql: &str,
    ) -> Result<u64> {
        if params.is_empty() {
            return self.execute(sql).await;
        }

        let stmt_id = self.handle;

        self.write_all(&Frame::new(READY, 0, 0).encode()).await?;
        self.read_message().await?;

        let exec = ExecMessage::new(sql, 0);
        self.write_all(&build_message(EXEC, stmt_id, &exec.encode_payload())).await?;
        let (exec_frame, exec_payload) = self.read_message().await?;
        if exec_frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&exec_payload);
            return Err(Error::QueryFailed(format!(
                "prepare failed: code={} type={} payload={}",
                exec_frame.response_code, exec_frame.msg_type, msg
            )));
        }

        self.stream_lob_params(stmt_id, params).await?;

        let bind_params = self.clear_off_row_placeholders(params);
        let bind_exec2 = BindExec2Message::new(false, false, bind_params);
        self.write_all(&bind_exec2.encode_frame(stmt_id)).await?;

        let rs = self.read_exec_response().await?;

        if self.auto_commit {
            self.do_commit().await?;
        }

        Ok(rs.total_row_count)
    }

    /// ExecuteBatch (a.go:401-455): one prepare + one BIND_EXEC2 carrying
    /// `rows.len()` value blocks; returns per-row affected counts from the
    /// response payload (flags bit0, zq.go:1318-1335). Off-row values are not
    /// supported in batch mode — use single executes for those (Go splits the
    /// batch the same way, a.go:414-440).
    pub async fn execute_batch(
        &mut self,
        sql: &str,
        rows: Vec<Vec<dameng_protocol::message::BindParam>>,
    ) -> Result<Vec<i64>> {
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let stmt_id = self.handle;
        self.write_all(&Frame::new(READY, 0, 0).encode()).await?;
        self.read_message().await?;

        // Prepare once (EXEC type 5) — the server infers parameter types.
        let exec = ExecMessage::new(sql, 0);
        self.write_all(&build_message(EXEC, stmt_id, &exec.encode_payload())).await?;
        let (exec_frame, exec_payload) = self.read_message().await?;
        if exec_frame.response_code < 0 {
            return Err(Error::QueryFailed(format!(
                "prepare failed: code={} payload={}",
                exec_frame.response_code,
                String::from_utf8_lossy(&exec_payload)
            )));
        }

        // One BIND_EXEC2 with batchCount = rows.len(); descriptors from row 0.
        let mut msg = BindExec2Message::new(self.auto_commit, false, Vec::new());
        msg.batch_rows = rows;
        self.write_all(&msg.encode_frame(stmt_id)).await?;

        let rs = self.read_exec_response().await?;

        if self.auto_commit {
            self.do_commit().await?;
        }

        if rs.last_insert_id != 0 {
            self.last_insert_id = rs.last_insert_id;
        }
        // per-row counts were captured by read_exec_response

        Ok(self.last_update_counts.clone())
    }

    /// Execute SELECT with bound params — does NOT commit.
    async fn do_query_with_params(
        &mut self,
        params: &[dameng_protocol::message::BindParam],
        sql: &str,
    ) -> Result<ResultSet> {
        if params.is_empty() {
            return self.query(sql).await;
        }

        let stmt_id = self.handle;

        self.write_all(&Frame::new(READY, 0, 0).encode()).await?;
        self.read_message().await?;

        let exec = ExecMessage::new(sql, 0);
        self.write_all(&build_message(EXEC, stmt_id, &exec.encode_payload())).await?;
        let (exec_frame, exec_payload) = self.read_message().await?;
        if exec_frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&exec_payload);
            return Err(Error::QueryFailed(format!(
                "prepare failed: code={} type={} payload={}",
                exec_frame.response_code, exec_frame.msg_type, msg
            )));
        }

        self.stream_lob_params(stmt_id, params).await?;

        let bind_params = self.clear_off_row_placeholders(params);
        let bind_exec2 = BindExec2Message::new(self.auto_commit, true, bind_params);
        self.write_all(&build_message(BIND_EXEC2, stmt_id, &bind_exec2.encode_payload())).await?;

        self.read_exec_response().await
    }

    /// Stream LOB data for off-row params (BLOB/CLOB > 2048 bytes).
    async fn stream_lob_params(
        &mut self,
        stmt_id: u32,
        params: &[dameng_protocol::message::BindParam],
    ) -> Result<()> {
        let off_row_params: Vec<usize> = params
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let is_lob = p.type_code == 13 || p.type_code == 14;
                is_lob && p.value.as_ref().map_or(false, |v| v.len() > 2048)
            })
            .map(|(i, _)| i)
            .collect();

        for &param_idx in &off_row_params {
            let param = &params[param_idx];
            if let Some(ref data) = param.value {
                for chunk in &split_lob_data(data) {
                    let lob_msg = LobDataMessage::new(param_idx as i16, chunk.clone());
                    let lob_payload = lob_msg.encode_payload(self.new_lob_flag);
                    self.write_all(&build_message(DM_LOB_DATA_MSG_TYPE, stmt_id, &lob_payload))
                        .await?;
                    let (lob_frame, _) = self.read_message().await?;
                    if lob_frame.response_code < 0 {
                        return Err(Error::QueryFailed(format!(
                            "LOB stream failed for param {}: code={}",
                            param_idx, lob_frame.response_code
                        )));
                    }
                }
            }
        }

        Ok(())
    }

    /// Clone params, clearing value for off-row LOB placeholders.
    fn clear_off_row_placeholders(
        &self,
        params: &[dameng_protocol::message::BindParam],
    ) -> Vec<dameng_protocol::message::BindParam> {
        let off_row_params: Vec<usize> = params
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                let is_lob = p.type_code == 13 || p.type_code == 14;
                is_lob && p.value.as_ref().map_or(false, |v| v.len() > 2048)
            })
            .map(|(i, _)| i)
            .collect();

        params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if off_row_params.contains(&i) {
                    let mut modified = p.clone();
                    modified.value = Some(vec![]);
                    modified
                } else {
                    p.clone()
                }
            })
            .collect()
    }

    /// Internal: execute SQL with pre-built BindParams (shared by sqlx/query builder modules).
    pub(crate) async fn do_execute_with_bind_params(
        &mut self,
        sql: &str,
        has_result_set: bool,
        params: &[dameng_protocol::message::BindParam],
    ) -> Result<ResultSet> {
        if params.is_empty() {
            if has_result_set {
                return self.query(sql).await;
            } else {
                self.execute(sql).await?;
                return Ok(ResultSet::new());
            }
        }

        let stmt_id = self.handle;

        self.write_all(&Frame::new(READY, 0, 0).encode()).await?;
        self.read_message().await?;

        let exec = ExecMessage::new(sql, 0);
        self.write_all(&build_message(EXEC, stmt_id, &exec.encode_payload())).await?;
        let (exec_frame, exec_payload) = self.read_message().await?;
        if exec_frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&exec_payload);
            return Err(Error::QueryFailed(format!(
                "prepare failed: code={} type={} payload={}",
                exec_frame.response_code, exec_frame.msg_type, msg
            )));
        }

        self.stream_lob_params(stmt_id, params).await?;

        let bind_params = self.clear_off_row_placeholders(params);
        let bind_exec2 = BindExec2Message::new(self.auto_commit, has_result_set, bind_params);
        self.write_all(&bind_exec2.encode_frame(stmt_id)).await?;

        let rs = self.read_exec_response().await?;

        if self.auto_commit && !has_result_set {
            self.do_commit().await?;
        }

        Ok(rs)
    }

    /// Execute a SQL statement and return the number of affected rows.
    /// Use for DML: INSERT, UPDATE, DELETE, CREATE, DROP, COMMIT, ROLLBACK.
    /// When auto_commit is true (default), a COMMIT is sent after each statement.
    pub async fn execute(&mut self, sql: &str) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let ready_frame = Frame::new(READY, 0, 0);
        self.write_all(&ready_frame.encode()).await?;
        self.read_message().await?;

        let exec = ExecMessage::new(sql, 0);
        let frame_bytes =
            dameng_protocol::message::exec::encode_ope_frame(0, self.auto_commit, false, &exec.encode_payload());
        self.write_all(&frame_bytes).await?;

        // Parse the response to get actual affected row count
        let rs = self.read_exec_response().await?;

        // DM server doesn't auto-commit by default. When auto_commit is true,
        // send a COMMIT after each statement to match the expected behavior.
        if self.auto_commit {
            self.do_commit().await?;
        }

        Ok(rs.total_row_count)
    }

    /// Execute a SQL SELECT query and return the result set.
    pub async fn query(&mut self, sql: &str) -> Result<ResultSet> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let ready_frame = Frame::new(READY, 0, 0);
        self.write_all(&ready_frame.encode()).await?;
        self.read_message().await?;

        // Use OPE(91) for SELECT — returns ACK with inline EXEC_RESPONSE data
        let exec = ExecMessage::new(sql, 0);
        let frame_bytes =
            dameng_protocol::message::exec::encode_ope_frame(0, self.auto_commit, true, &exec.encode_payload());
        self.write_all(&frame_bytes).await?;
        self.read_exec_response().await
    }

    /// Fetch more rows from a result set using the FETCH protocol (msg_type=7).
    ///
    /// This enables pagination for large result sets. After calling `query()` or
    /// `execute_with_params()`, use this method to retrieve the next batch of rows.
    ///
    /// # Arguments
    /// * `result_set` - The ResultSet from the initial query (will be mutated)
    /// * `start_row` - The absolute row index to fetch from (0-based)
    /// * `prefetch_bytes` - Maximum bytes to fetch (clamped to [32, 65536])
    ///
    /// # Returns
    /// The total row count in the result set (from the server).
    pub async fn fetch_more(
        &mut self,
        result_set: &mut ResultSet,
        start_row: usize,
        prefetch_bytes: i32,
    ) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let fetch = FetchMessage::new(start_row as i64, result_set.cursor_id, prefetch_bytes);
        let fetch_payload = fetch.encode_payload();
        self.write_all(&build_message(FETCH, self.handle, &fetch_payload)).await?;

        let (frame, payload) = self.read_message().await?;
        if frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&payload);
            return Err(Error::QueryFailed(format!(
                "fetch failed: code={} type={} payload={}",
                frame.response_code, frame.msg_type, msg
            )));
        }

        let fetch_resp = FetchResponse::from_wire(
            &frame.header_area,
            &payload,
            &result_set.columns,
            self.server_encoding,
        )
        .map_err(|e| Error::Protocol(e))?;

        result_set.rows.extend(fetch_resp.rows);
        result_set.total_row_count = fetch_resp.total_row_count as u64;

        if result_set.columns.is_empty() && !fetch_resp.columns.is_empty() {
            result_set.columns = fetch_resp.columns;
        }

        Ok(result_set.total_row_count)
    }

    /// Send a READY keepalive and read the ACK.
    pub async fn ready(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let ready = ReadyMessage::new();
        let payload = ready.encode_payload();
        self.write_all(&build_message(READY, self.handle, &payload)).await?;
        let (frame, _) = self.read_message().await?;
        if frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected ACK for READY got msg_type={}",
                frame.msg_type
            )));
        }
        Ok(())
    }

    /// Internal commit - sends the COMMIT protocol message.
    async fn do_commit(&mut self) -> Result<()> {
        let commit = CommitMessage;
        let payload = commit.encode_payload();
        self.write_all(&build_message(COMMIT, self.handle, &payload)).await?;
        let (frame, _payload) = self.read_message().await?;
        if frame.msg_type != ACK && frame.msg_type != EXEC_RESPONSE {
            return Err(Error::ConnectionFailed(format!(
                "expected ACK/EXEC_RESPONSE for COMMIT got msg_type={}",
                frame.msg_type
            )));
        }
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "COMMIT failed with resp_code={}",
                frame.response_code
            )));
        }
        Ok(())
    }

    /// Commit the current transaction and re-enable auto-commit.
    pub async fn commit(&mut self) -> Result<()> {
        self.do_commit().await?;
        self.auto_commit = true;
        self.in_trx = false;
        // COMMIT may also invalidate the server-side statement handle.
        // Reset to 0 so the next execute() will allocate a fresh one.
        self.handle = 0;
        Ok(())
    }

    /// Rollback the current transaction and re-enable auto-commit.
    pub async fn rollback(&mut self) -> Result<()> {
        self.in_trx = false;
        let rollback = RollbackMessage;
        let payload = rollback.encode_payload();
        self.write_all(&build_message(ROLLBACK, self.handle, &payload)).await?;
        let (frame, _) = self.read_message().await?;
        if frame.msg_type != ACK && frame.msg_type != EXEC_RESPONSE {
            return Err(Error::ConnectionFailed(format!(
                "expected ACK/EXEC_RESPONSE for ROLLBACK got msg_type={}",
                frame.msg_type
            )));
        }
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "ROLLBACK failed with resp_code={}",
                frame.response_code
            )));
        }
        self.auto_commit = true;
        // ROLLBACK invalidates the server-side statement handle (-2106).
        // Reset to 0 so the next execute() will allocate a fresh one.
        self.handle = 0;
        Ok(())
    }

    /// Set transaction isolation level.
    ///
    /// Sends a SET_ISOLATION (type 52) message to the DM server.
    /// Supported levels: ReadUncommitted, ReadCommitted, RepeatableRead, Serializable.
    pub async fn set_isolation(&mut self, level: IsolationLevel) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let msg = SetIsolationMessage::new(level);
        let frame = msg.encode_frame(self.handle);
        self.write_all(&frame).await?;
        let (frame, payload) = self.read_message().await?;
        if frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&payload);
            return Err(Error::QueryFailed(format!(
                "set isolation failed: code={} type={} payload={}",
                frame.response_code, frame.msg_type, msg
            )));
        }
        self.isolation_level = level;
        Ok(())
    }

    /// Get current transaction isolation level.
    pub fn get_isolation_level(&self) -> IsolationLevel {
        self.isolation_level
    }

    async fn read_exec_response(&mut self) -> Result<ResultSet> {
        let (frame, payload) = self.read_message().await?;

        // Check for error response first
        if frame.response_code < 0 {
            let mut error_detail = format!("response_code={}", frame.response_code);
            if payload.len() >= 16 {
                let msg_len = u32::from_le_bytes([
                    payload[12],
                    payload.get(13).copied().unwrap_or(0),
                    payload.get(14).copied().unwrap_or(0),
                    payload.get(15).copied().unwrap_or(0),
                ]) as usize;
                if msg_len > 0 && payload.len() >= 16 + msg_len {
                    let msg = decode_error_msg(self.server_encoding, &payload[16..16 + msg_len]);
                    error_detail = format!("{}: {}", frame.response_code, msg);
                }
            }
            return Err(Error::QueryFailed(error_detail));
        }

        if frame.msg_type == ACK && payload.is_empty() {
            // DML: empty ACK — affected rows in header @24, and for
            // update_count == 1 the generated identity value in rowid@43
            // (dm_build_334: flags bit1 clear → lastInsertId = rowid).
            let affected = frame.update_count;
            let info = dameng_protocol::message::response::ExecRetInfo::parse(&frame.header_area)
                .unwrap_or_default();
            let last_id = if info.flags & 0x02 == 0 && info.update_count == 1 {
                info.row_id
            } else {
                0
            };
            self.last_insert_id = last_id;
            let mut rs = ResultSet::with_data(Vec::new(), Vec::new(), 0, affected);
            rs.last_insert_id = last_id;
            return Ok(rs);
        }

        // Helper to convert ExecResponse into ResultSet
        let mut parse_rows = |payload: &[u8], header_area: &[u8; 44]| -> Result<ResultSet> {
            let resp = ExecResponse::from_wire(header_area, payload, self.server_encoding)?;
            let rows: Vec<Row> = resp.rows;
            let total = if resp.col_count == 0 {
                resp.update_count as u64
            } else if resp.row_count > 0 {
                resp.row_count as u64
            } else {
                rows.len() as u64
            };
            let mut rs = ResultSet::with_data(resp.columns, rows, 0, total);
            rs.last_insert_id = resp.last_insert_id;
            self.last_insert_id = resp.last_insert_id;
            self.last_out_params = resp.out_params.clone();
            self.last_update_counts = resp.update_counts.clone();
            Ok(rs)
        };

        if frame.msg_type == ACK {
            // OPE (type 91) returns ACK with inline row data in payload
            return parse_rows(&payload, &frame.header_area);
        }
        if frame.msg_type == EXEC_RESPONSE || frame.msg_type == 160 {
            return parse_rows(&payload, &frame.header_area);
        }
        Err(Error::ConnectionFailed(format!(
            "unexpected response msg_type={}",
            frame.msg_type
        )))
    }

    async fn read_message(&mut self) -> Result<(Frame, Vec<u8>)> {
        let read_timeout = self.read_timeout;
        let fut = self.read_message_inner();
        match tokio::time::timeout(read_timeout, fut).await {
            Ok(r) => r,
            Err(_) => {
                // Mirror the Go driver's context-cancel: destroy the
                // connection so later calls fail fast instead of hanging.
                // (timeout() consumed the inner future, so `self` is free.)
                if let Some(s) = self.stream.as_mut() {
                    s.kill().await;
                }
                self.state = State::Closed;
                Err(Error::Timeout(format!(
                    "read timed out after {read_timeout:?} (connection closed)"
                )))
            }
        }
    }

    async fn read_message_inner(&mut self) -> Result<(Frame, Vec<u8>)> {
        let stream = self.stream.as_mut().ok_or(Error::NotConnected)?;
        let mut buf = BytesMut::with_capacity(FRAME_HEADER_SIZE + 4096);

        // Read header using read_buf for zero-copy
        while buf.len() < FRAME_HEADER_SIZE {
            let n = stream.read_buf(&mut buf).await?;
            if n == 0 {
                return Err(Error::ConnectionFailed("connection closed".to_string()));
            }
        }

        let frame = Frame::parse(&mut buf)?;

        // Read payload using read_buf
        let body_len = frame.body_len.max(0) as usize;
        while buf.len() < body_len {
            let n = stream.read_buf(&mut buf).await?;
            if n == 0 {
                return Err(Error::ConnectionFailed("connection closed during payload".to_string()));
            }
        }

        let payload = buf[..body_len].to_vec();
        Ok((frame, payload))
    }

    async fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let stream = self.stream.as_mut().ok_or(Error::NotConnected)?;
        stream.write_all(data).await?;
        Ok(())
    }

    /// Read output parameter values after executing a stored procedure.
    ///
    /// When a stored procedure is executed with OUTPUT or INPUT_OUTPUT parameters,
    /// the server returns the output values in the EXEC_RESPONSE frame. This method
    /// extracts those raw byte values so they can be decoded with
    /// `parse_output_param_value()`.
    ///
    /// # Arguments
    /// * `params` - The original `BindParam` slice used in the execute call.
    ///              Only parameters with `direction` of `Output` or `InputOutput` are included.
    ///
    /// # Returns
    /// A vector of `(type_code, raw_bytes)` tuples, one per output parameter,
    /// in the same order as the input parameters. Empty byte vectors indicate NULL.
    pub fn read_output_params(&self, params: &[BindParam]) -> Vec<(i32, Vec<u8>)> {
        params.iter()
            .filter(|p| {
                p.direction == dameng_protocol::message::bind::ParameterDirection::Output
                    || p.direction == dameng_protocol::message::bind::ParameterDirection::InputOutput
            })
            .map(|p| {
                let raw = p.value.clone().unwrap_or_default();
                (p.type_code, raw)
            })
            .collect()
    }

    /// Read the full content of a LOB (CLOB/BLOB) identified by a locator.
    ///
    /// This method first gets the LOB length via LOBGETLEN (msg_type=31),
    /// then reads the content in chunks via LOBREAD (msg_type=32).
    ///
    /// Returns `Ok(Vec<u8>)` containing the full LOB content.
    ///
    /// **Important**: The LOB locator is only valid within the current transaction.
    /// If auto_commit is enabled, the locator may be invalidated after the query
    /// that produced it is committed. In that case, disable auto_commit before
    /// calling this method.
    pub async fn read_lob(&mut self, locator: &dameng_types::LobLocator) -> Result<Vec<u8>> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        // Step 1: Get LOB length via LOBGETLEN (msg 29 — zq.go:1895-1928).
        let getlen_msg = LobGetLenMessage::new(locator.clone());
        let getlen_payload = getlen_msg.encode_payload(self.new_lob_flag);
        self.write_all(&build_message(LOB_GETLEN, self.handle, &getlen_payload)).await?;
        let (getlen_frame, getlen_resp_payload) = self.read_message().await?;
        if getlen_frame.response_code < 0 {
            return Err(Error::QueryFailed(format!(
                "LOBGETLEN failed: code={} type={}",
                getlen_frame.response_code, getlen_frame.msg_type
            )));
        }
        let getlen_resp = LobGetLenResponse::from_bytes(&getlen_resp_payload)?;
        let total_len = getlen_resp.length as usize;

        if total_len == 0 {
            return Ok(vec![]);
        }

        // Step 2: chunked LOBREAD (msg 32) — Go chunk sizes 32000/16000.
        let max_chunk = if locator.is_clob { 16000 } else { 32000 };

        let mut result = Vec::with_capacity(total_len);
        let mut position: i32 = 0;
        let mut cur_locator = locator.clone();
        cur_locator.init_cursor();

        while (position as usize) < total_len {
            let remaining = total_len - position as usize;
            let chunk_size = std::cmp::min(remaining, max_chunk) as i32;

            let read_msg =
                LobReadMessage::new(cur_locator.clone(), position, chunk_size, self.new_lob_flag);
            let read_payload = read_msg.encode_payload();
            self.write_all(&build_message(LOB_READ, self.handle, &read_payload)).await?;
            let (read_frame, read_resp_payload) = self.read_message().await?;
            if read_frame.response_code < 0 {
                return Err(Error::QueryFailed(format!(
                    "LOBREAD failed at pos {}: code={} type={}",
                    position, read_frame.response_code, read_frame.msg_type
                )));
            }
            let read_resp = LobReadResponse::from_bytes(&read_resp_payload)?;

            if read_resp.data.is_empty() {
                break;
            }

            if locator.is_clob {
                let decoded = decode_from_server(self.server_encoding, &read_resp.data);
                result.extend_from_slice(decoded.as_bytes());
                let chars = decoded.chars().count() as i32;
                position += if read_resp.char_len > 0 {
                    read_resp.char_len as i32
                } else {
                    chars
                };
            } else {
                result.extend_from_slice(&read_resp.data);
                position += read_resp.data.len() as i32;
            }

            cur_locator.update_cursor(read_resp.cur_file_id, read_resp.cur_page_no, read_resp.total_offset);

            if read_resp.read_over {
                break;
            }
        }

        Ok(result)
    }

    /// [DEPRECATED] No LOBFREE message exists in the official DM protocol.
    /// Server-side LOB state is reclaimed per transaction/session.
    #[deprecated(note = "no LOBFREE opcode exists in the DM protocol")]
    pub async fn free_lob(&mut self, _locator: &dameng_types::LobLocator) -> Result<()> {
        Ok(())
    }

    /// Gracefully close the connection to the server.
    ///
    /// Sends a CLOSE message to release server resources,
    /// then shuts down the TCP connection.
    pub async fn close(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Ok(());
        }
        let close = CloseMessage;
        let payload = close.encode_payload();
        let _ = self.write_all(&build_message(CLOSE, self.handle, &payload)).await;
        let _ = self.read_message().await;
        self.state = State::Closed;
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        // Try to send CLOSE via try_write on TCP streams; skip for TLS.
        if matches!(self.state, State::Ready) {
            let close_msg = CloseMessage;
            let payload = close_msg.encode_payload();
            let frame_data = build_message(CLOSE, self.handle, &payload);
            if let Some(Stream::Tcp(s)) = &mut self.stream {
                use tokio::io::AsyncWriteExt;
                let _ = s.try_write(&frame_data);
            }
        }
        // Shutdown the underlying TCP stream
        if let Some(stream) = self.stream.take() {
            match stream {
                Stream::Tcp(s) => {
                    if let Ok(std_stream) = s.into_std() {
                        let _ = std_stream.shutdown(std::net::Shutdown::Both);
                    }
                }
                Stream::Tls(_s) => {
                    // TLS stream: drop will close the connection
                }
            }
        }
        self.state = State::Closed;
    }
}


pub(crate) fn build_message(msg_type: u8, handle: u32, payload: &[u8]) -> Vec<u8> {
    let frame = Frame::new(msg_type, handle, payload.len() as i32);
    let mut result = frame.encode().to_vec();
    result.extend_from_slice(payload);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_client_new() {
        let client = Client::new("localhost", 5236);
        assert_eq!(client.host, "localhost");
        assert_eq!(client.port, 5236);
        assert_eq!(client.state, State::Closed);
    }

    #[test]
    fn test_build_message_size() {
        let msg = build_message(5, 1, b"SELECT 1");
        assert_eq!(msg.len(), FRAME_HEADER_SIZE + 8);
    }

    #[test]
    fn test_build_message_frame() {
        let msg = build_message(200, 0, &[0u8; 10]);
        let mut buf = BytesMut::from(&msg[..]);
        let frame = Frame::parse(&mut buf).unwrap();
        assert_eq!(frame.msg_type, 200);
        assert_eq!(frame.handle, 0);
        assert_eq!(frame.body_len, 10);
    }

    #[tokio::test]
    async fn test_execute_not_connected() {
        let mut client = Client::new("test", 5236);
        let result = client.execute("SELECT 1").await;
        assert!(matches!(result, Err(Error::NotConnected)));
    }

    #[tokio::test]
    async fn test_commit_not_connected() {
        let mut client = Client::new("test", 5236);
        let result = client.commit().await;
        assert!(matches!(result, Err(Error::NotConnected)));
    }

    #[tokio::test]
    async fn test_rollback_not_connected() {
        let mut client = Client::new("test", 5236);
        let result = client.rollback().await;
        assert!(matches!(result, Err(Error::NotConnected)));
    }
}
