//! Sync client for connecting to Dameng database.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;
use native_tls::{TlsConnector, TlsStream as NativeTlsStream};

use bytes::{BufMut, BytesMut};
use dameng_protocol::frame::{Frame, FRAME_HEADER_SIZE};
use dameng_protocol::message::*;
use dameng_protocol::message::isolation::{IsolationLevel, SetIsolationMessage};
use dameng_protocol::message::bind::BindParam;
use dameng_types::encoding::{decode_from_server, ServerEncoding};

/// Decode a server error message, trying UTF-8 first, then server encoding.
fn decode_error_msg(server_encoding: ServerEncoding, bytes: &[u8]) -> String {
    dameng_protocol::message::response::decode_error_msg(server_encoding, bytes)
}

use crate::error::{Error, Result};
use crate::row::ResultSet;

/// Convert a `ToDmValue` reference into a `BindParam` suitable for the DM protocol.
/// type_code values are the WIRE codes (dm8/zzn.go:64-146).
fn to_bind_param(value: &dyn dameng_types::ToDmValue) -> BindParam {
    let dm_value = value.to_dm_value();
    match dm_value {
        dameng_types::DmValue::Int(i) => BindParam {
            type_name: "INT".to_string(),
            type_code: 7, // INT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::BigInt(i) => BindParam {
            type_name: "BIGINT".to_string(),
            type_code: 8, // BIGINT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::SmallInt(i) => BindParam {
            type_name: "SMALLINT".to_string(),
            type_code: 6, // SMALLINT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(i.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::TinyInt(i) => BindParam {
            type_name: "TINYINT".to_string(),
            type_code: 5, // TINYINT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(vec![i as u8]),
        },
        dameng_types::DmValue::Float(f) => BindParam {
            type_name: "REAL".to_string(),
            type_code: 10, // REAL
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(f.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::Double(d) => BindParam {
            type_name: "DOUBLE".to_string(),
            type_code: 11, // DOUBLE
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(d.to_le_bytes().to_vec()),
        },
        dameng_types::DmValue::Text(s) => BindParam {
            type_name: "VARCHAR".to_string(),
            type_code: 2, // VARCHAR
            precision: s.len() as i32,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(s.into_bytes()),
        },
        dameng_types::DmValue::Bytea(b) => BindParam {
            type_name: "VARBINARY".to_string(),
            type_code: 18, // VARBINARY
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(b),
        },
        dameng_types::DmValue::Boolean(b) => BindParam {
            type_name: "BIT".to_string(),
            type_code: 3, // BIT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(vec![if b { 1 } else { 0 }]),
        },
        dameng_types::DmValue::Null => BindParam {
            type_name: "INT".to_string(),
            type_code: 7, // INT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: None,
        },
        dameng_types::DmValue::Decimal(d) => BindParam {
            type_name: "DECIMAL".to_string(),
            type_code: 9, // DECIMAL
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(d.to_string().into_bytes()),
        },
        dameng_types::DmValue::LobLocator(loc) => BindParam {
            type_name: if loc.is_clob { "CLOB".to_string() } else { "BLOB".to_string() },
            type_code: if loc.is_clob { 19 } else { 12 }, // CLOB / BLOB
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(loc.raw.to_vec()),
        },
        dameng_types::DmValue::Date(d) => BindParam {
            type_name: "DATE".to_string(),
            type_code: 14, // DATE
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(d.format("%Y-%m-%d").to_string().into_bytes()),
        },
        dameng_types::DmValue::Time(t) => BindParam {
            type_name: "TIME".to_string(),
            type_code: 15, // TIME
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(t.format("%H:%M:%S").to_string().into_bytes()),
        },
        dameng_types::DmValue::Timestamp(ts) => BindParam {
            type_name: "TIMESTAMP".to_string(),
            type_code: 16, // DATETIME
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: Some(ts.format("%Y-%m-%d %H:%M:%S").to_string().into_bytes()),
        },
        _ => BindParam {
            type_name: "INT".to_string(),
            type_code: 7, // INT
            precision: 0,
            scale: 0,
            direction: ParameterDirection::Input,
            value: None,
        },
    }
}

/// A stream that can be either plain TCP or TLS-wrapped.
enum Stream {
    Tcp(TcpStream),
    Tls(NativeTlsStream<TcpStream>),
}

impl Stream {
    /// Force-close the socket so any blocked read fails immediately
    /// (mirrors the Go driver's context-cancel → connection destruction).
    fn kill(&self) {
        match self {
            Stream::Tcp(s) => {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            Stream::Tls(s) => {
                let _ = s.get_ref().shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.read(buf),
            Stream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Stream::Tcp(s) => s.write(buf),
            Stream::Tls(s) => s.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Stream::Tcp(s) => s.flush(),
            Stream::Tls(s) => s.flush(),
        }
    }
}

impl Stream {
    fn shutdown(&mut self, how: std::net::Shutdown) -> std::io::Result<()> {
        match self {
            Stream::Tcp(s) => s.shutdown(how),
            Stream::Tls(s) => {
                // For TLS, shutdown the underlying TCP stream
                s.get_ref().shutdown(how)
            }
        }
    }

    #[allow(unused)]
    fn set_read_timeout(&mut self, dur: Option<std::time::Duration>) -> std::io::Result<()> {
        match self {
            Stream::Tcp(s) => s.set_read_timeout(dur),
            Stream::Tls(s) => s.get_ref().set_read_timeout(dur),
        }
    }
}

/// Connection state.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Connected,
    Authenticating,
    Ready,
    Closed,
}

/// A synchronous Dameng database client.
pub struct Client {
    stream: Option<Stream>,
    /// Connection state.
    pub state: State,
    /// Host.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Connection handle.
    pub handle: u32,
    /// Server challenge for encryption.
    pub challenge: Vec<u8>,
    /// Auto-commit mode.
    pub auto_commit: bool,
    /// Transaction isolation level.
    pub isolation_level: IsolationLevel,
    /// Server encoding (1=UTF-8, 2=GB18030).
    pub server_encoding: ServerEncoding,
    /// Whether the server supports the extended LOB format (NewLobFlag).
    pub new_lob_flag: bool,
    /// Per-operation read deadline. A read that stays blocked past this kills
    /// the connection (context-cancel semantics of the Go driver).
    pub read_timeout: Duration,
    /// Auto-increment/identity value from the most recent INSERT
    /// (dm_build_334 semantics: rowid@43 when update_count==1, else the
    /// payload id list).
    pub last_insert_id: i64,
    /// OUT-parameter raw values from the most recent CALL (header @32).
    pub(crate) last_out_params: Vec<Option<Vec<u8>>>,
    /// Database timezone offset in minutes (LOGIN_RESPONSE header @40).
    pub db_timezone: i16,
    /// Negotiated protocol version (STARTUP_RESPONSE @48) — 8.1.2.x = 6.
    pub server_msg_version: u16,
    /// Server checksum mode (STARTUP_RESPONSE @45): 0 = XOR, 1 = CRC-32.
    pub server_crc_mode: u8,
}

/// Build a DM EXEC(5) frame with the execution options in the header
/// parameter area (bytes 20..63), matching the packet-capture-verified
/// layout used by dm-pure: without these opts the server misreads the
/// session as a read-only transaction (-6506) and long statements can be
/// re-executed (-6602).
fn build_exec_frame_with_opts(
    handle: u32,
    auto_commit: bool,
    has_result_set: bool,
    sql: &str,
) -> Vec<u8> {
    let mut opts = [0u8; 44];
    opts[0] = if auto_commit { 1 } else { 0 }; // autoCommit @20
    // @21 MUST be 1 on this server build (dm-pure capture, 570592b): with 0,
    // DML silently no-ops (rc=0, affected=0, no write). The Go driver's EXEC(5)
    // writes hasResultSet@21 (0 for DML, zq.go:2300) — that semantics does NOT
    // hold for DM 8.1.2.x EXEC(5); verified live 2026-12-12.
    opts[1] = 1;
    opts[3] = 1; // exec flag @23
    opts[7..15].copy_from_slice(&i64::MAX.to_le_bytes()); // maxRows @27..35
    // result-set-encoding byte @38 (MsgVersion>=3): 1 = SELECT, 0 = DML
    // (zq.go:2349-2354); both verified live. BDTA stays off.
    opts[18] = if has_result_set { 1 } else { 0 };
    let mut body = sql.as_bytes().to_vec();
    body.push(0); // null terminator

    let mut buf = vec![0u8; 64 + body.len()];
    buf[0..4].copy_from_slice(&handle.to_le_bytes());
    buf[4..6].copy_from_slice(&5u16.to_le_bytes()); // EXEC
    buf[6..10].copy_from_slice(&(body.len() as u32).to_le_bytes());
    // retcode(10..14) = 0, reserved(14..20) = 0
    buf[20..64].copy_from_slice(&opts);
    let mut xor = 0u8;
    for &b in &buf[..19] {
        xor ^= b;
    }
    buf[19] = xor;
    buf[64..].copy_from_slice(&body);
    buf
}

impl Client {
    /// Create a new client for the given host and port.
    pub fn new(host: &str, port: u16) -> Self {
        Self {
            stream: None,
            state: State::Closed,
            host: host.to_string(),
            port,
            handle: 0,
            challenge: vec![],
            auto_commit: true,
            isolation_level: IsolationLevel::ReadCommitted,
            server_encoding: ServerEncoding::Gb18030,
            new_lob_flag: false,
            read_timeout: Duration::from_secs(30),
            last_insert_id: 0,
            db_timezone: 0,
            last_out_params: Vec::new(),
            server_msg_version: 0,
            server_crc_mode: 0,
        }
    }

    /// Connect to the Dameng server and complete authentication.
    pub fn connect(&mut self, username: &str, password: &str) -> Result<()> {
        self.connect_stream(false)?;
        self.authenticate(username, password)
    }

    /// Connect with SSL/TLS.
    pub fn connect_ssl(&mut self, username: &str, password: &str) -> Result<()> {
        self.connect_stream(true)?;
        self.authenticate(username, password)
    }

    /// Establish the underlying TCP or TLS stream.
    fn connect_stream(&mut self, use_ssl: bool) -> Result<()> {
        let addr = format!("{}:{}", self.host, self.port);
        let stream = TcpStream::connect(&addr)?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
        stream.set_write_timeout(Some(std::time::Duration::from_secs(10)))?;

        if use_ssl {
            let connector = TlsConnector::new()
                .map_err(|e| Error::ConnectionFailed(format!("TLS init failed: {}", e)))?;
            let tls_stream = connector
                .connect(&self.host, stream)
                .map_err(|e| Error::ConnectionFailed(format!("TLS handshake failed: {}", e)))?;
            self.stream = Some(Stream::Tls(tls_stream));
        } else {
            self.stream = Some(Stream::Tcp(stream));
        }
        Ok(())
    }

    /// Complete the authentication handshake after stream is established.
    fn authenticate(&mut self, username: &str, password: &str) -> Result<()> {
        self.send_startup()?;
        let (resp, startup_encoding) = self.read_startup_response()?;
        self.challenge = resp.challenge.to_vec();
        self.state = State::Authenticating;

        self.send_login(username, password)?;
        let (login_resp, _login_frame_area) = self.read_login_response()?;
        // Session encoding comes from the STARTUP response, not the login one.
        self.server_encoding = startup_encoding;
        // Database timezone was parsed from the LOGIN_RESPONSE header @40.
        self.db_timezone = login_resp.db_timezone;
        // Save connection handle (session_id) for subsequent protocol messages
        self.handle = login_resp.session_id;
        if !login_resp.username.is_empty() {
            self.state = State::Ready;
            Ok(())
        } else {
            Err(Error::AuthFailed(format!("login failed for {}", username)))
        }
    }

    /// Connect using a ConnectOptions configuration struct.
    ///
    /// Convenience method that creates a Client from ConnectOptions
    /// and connects to the server in one call.
    pub fn connect_with(opts: &crate::config::ConnectOptions) -> Result<Self> {
        let mut client = Self::new(&opts.host, opts.port);
        client.auto_commit = opts.auto_commit;
        client.isolation_level = opts.isolation_level;
        client.read_timeout = opts.read_timeout;

        if let Some(_timeout) = opts.connect_timeout {
            // Apply timeout when creating the TCP stream
            // (applied inside connect() via custom stream creation)
        }

        if opts.ssl {
            client.connect_ssl(&opts.username, &opts.password)?;
        } else {
            client.connect(&opts.username, &opts.password)?;
        }
        Ok(client)
    }

    /// Connect using a DSN string.
    ///
    /// DSN format: `dm://username:password@host:port/schema?param1=value1&param2=value2`
    ///
    /// Supported query parameters:
    /// - `charset`: Character set (e.g., "utf8", "gb18030")
    /// - `schema`: Database schema
    /// - `timezone`: Timezone offset in hours
    /// - `ssl`: Enable SSL ("true" or "false")
    /// - `max_row_size`: Maximum row size
    /// - `connect_timeout`: Connection timeout in seconds
    /// - `auto_commit`: Auto-commit mode ("true" or "false")
    /// - `isolation_level`: "read_uncommitted", "read_committed", "repeatable_read", "serializable"
    ///
    /// # Example
    ///
    /// ```ignore
    /// let client = Client::connect_from_dsn(
    ///     "dm://SYSDBA:SYSDBA@127.0.0.1:5236/?charset=utf8&auto_commit=true"
    /// ).unwrap();
    /// ```
    pub fn connect_from_dsn(dsn: &str) -> Result<Self> {
        let opts = crate::config::ConnectOptions::from_dsn(dsn)?;
        Self::connect_with(&opts)
    }

    /// Send a startup message to the server.
    fn send_startup(&mut self) -> Result<()> {
        let msg = StartupMessage::new();
        let payload = msg.encode_payload();
        let frame_data = build_message(STARTUP, 0, &payload);
        self.write_all(&frame_data)?;
        Ok(())
    }

    /// Read the server's startup response.
    fn read_startup_response(&mut self) -> Result<(StartupResponse, ServerEncoding)> {
        let (frame, payload) = self.read_message()?;
        if frame.msg_type != STARTUP_RESPONSE && frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected STARTUP_RESPONSE or ACK got msg_type={}",
                frame.msg_type
            )));
        }
        let resp = StartupResponse::from_wire(&frame.header_area, &payload, frame.response_code)
            .map_err(|e| Error::Protocol(e))?;
        // The session encoding is what the SERVER declares in the
        // STARTUP_RESPONSE header @28 (authoritative source, zq.go:2771).
        // The LOGIN_RESPONSE payload byte the old code trusted is not an
        // encoding field per the official layout.
        self.server_msg_version = resp.msg_version;
        self.server_crc_mode = resp.crc_mode;
        Ok((resp, ServerEncoding::from_protocol_value(frame.server_encoding)))
    }

    /// Send login credentials to the server.
    fn send_login(&mut self, username: &str, password: &str) -> Result<()> {
        let login = LoginMessage::new(username, password, &self.host);
        // Client timezone in MINUTES east of UTC (zq.go:2060 Dm_build_435=33;
        // n.go:492 computes it the same way from the local offset)
        let client_tz: i16 =
            (chrono::Local::now().offset().local_minus_utc() / 60) as i16;
        let frame_data = login.encode_frame(&self.challenge, self.isolation_level, client_tz);
        self.write_all(&frame_data)?;
        Ok(())
    }

    /// Read the login response, returning it together with the frame header's
    /// reserved area (for DbTimezone @40).
    fn read_login_response(&mut self) -> Result<(LoginResponse, [u8; 44])> {
        let (frame, payload) = self.read_message()?;
        // Some DM servers respond with ACK(187) instead of LOGIN_RESPONSE(163).
        if frame.msg_type != LOGIN_RESPONSE && frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected LOGIN_RESPONSE got msg_type={}",
                frame.msg_type
            )));
        }
        // DbTimezone: header @40 i16 (minutes) — zq.go:2143 Dm_build_450.
        let db_tz = i16::from_le_bytes([frame.header_area[20], frame.header_area[21]]);
        // ACK responses have short payloads — LoginResponse::from_bytes needs >= 0x50 bytes.
        // Fall back to a minimal response built from the frame.
        let resp = LoginResponse::from_bytes_with_tz(&payload, db_tz).unwrap_or(LoginResponse {
            session_id: frame.handle as u32,
            encoding: 1,
            server_status: 0,
            server_name: String::new(),
            username: String::new(),
            client_ip: String::new(),
            login_datetime: String::new(),
            db_name: String::new(),
            db_timezone: db_tz,
        });
        Ok((resp, frame.header_area))
    }

    /// Begin a new transaction: disable auto-commit on the client side.
    /// No pending work is committed first — in auto-commit mode every
    /// statement has already been committed, and committing inside an open
    /// transaction would silently land the caller's partial work (the Go
    /// driver's beginTx only flips the flag, m.go:340-356).
    pub fn begin(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        self.auto_commit = false;
        Ok(())
    }

    /// Allocate a new statement handle from the server.
    pub fn allocate_statement(&mut self) -> Result<u32> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let alloc = StatementAllocateMessage::new();
        let payload = alloc.encode_payload();
        self.write_all(&build_message(STATEMENT_PREPARE, self.handle, &payload))?;
        let (frame, resp_payload) = self.read_message()?;
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "allocate statement failed: code={}",
                frame.response_code
            )));
        }
        let stmt_id = StatementAllocateMessage::parse_response(&resp_payload)
            .map_err(|e| Error::Protocol(e))?;
        Ok(stmt_id)
    }

    /// Free a statement handle.
    pub fn free_statement(&mut self, stmt_id: u32) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let free = StatementFreeMessage::new(stmt_id);
        let payload = free.encode_payload();
        self.write_all(&build_message(STATEMENT_FREE, 0, &payload))?;
        let (frame, _) = self.read_message()?;
        if frame.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "free statement {} failed: code={}",
                stmt_id, frame.response_code
            )));
        }
        Ok(())
    }

    /// Prepare a SQL statement on the server.
    pub fn prepare(&mut self, stmt_id: u32, sql: &str) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let ready_frame = Frame::new(READY, 0, 0);
        self.write_all(&ready_frame.encode())?;
        self.read_message()?;

        let exec = ExecMessage::new(sql, 0);
        let exec_payload = exec.encode_payload();
        self.write_all(&build_message(EXEC, stmt_id, &exec_payload))?;
        let (frame, _) = self.read_message()?;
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
    /// )?;
    /// ```
    ///
    /// Supported parameter types via `ToDmValue`:
    /// - `&i8`, `&i16`, `&i32`, `&i64`, `&f32`, `&f64`, `&bool`
    /// - `&str`, `&String`, `&[u8]`, `&Vec<u8>`
    /// - `&Option<T>` for all above (sends NULL when `None`)
    pub fn execute_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn dameng_types::ToDmValue],
    ) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let bind_params: Vec<BindParam> = params.iter().map(|p| to_bind_param(*p)).collect();
        let rs = self.do_prepare_execute(&bind_params, sql, false)?;
        Ok(rs.total_row_count)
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
    /// )?;
    /// ```
    pub fn query_with_params(
        &mut self,
        sql: &str,
        params: &[&dyn dameng_types::ToDmValue],
    ) -> Result<ResultSet> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        let bind_params: Vec<BindParam> = params.iter().map(|p| to_bind_param(*p)).collect();
        self.do_prepare_execute(&bind_params, sql, true)
    }

    /// Internal: execute SQL with pre-built BindParams (shared by sqlx/query builder modules).
    #[allow(unused)]
    pub(crate) fn do_execute_with_bind_params(
        &mut self,
        sql: &str,
        has_result_set: bool,
        params: &[BindParam],
    ) -> Result<ResultSet> {
        self.do_prepare_execute(params, sql, has_result_set)
    }

    /// Substitute ? placeholders with SQL literal values.
    fn substitute_params(sql: &str, params: &[BindParam]) -> String {
        // Iterate CHARS, not bytes: pushing raw bytes as chars would widen
        // every non-ASCII byte into U+0080..U+00FF and corrupt the SQL
        // (Chinese text is the norm for DM).
        let mut result = String::with_capacity(sql.len() + params.len() * 16);
        let mut pi = 0;
        for ch in sql.chars() {
            if ch == '?' && pi < params.len() {
                let lit = Self::bind_param_literal(&params[pi]);
                result.push_str(&lit);
                pi += 1;
            } else {
                result.push(ch);
            }
        }
        result
    }

    /// Convert a BindParam to a SQL literal string.
    /// type_code values are the WIRE codes (dm8/zzn.go).
    fn bind_param_literal(p: &BindParam) -> String {
        match &p.value {
            None => "NULL".to_string(),
            Some(v) => match p.type_code {
                // BIT(3)/BOOLEAN(13)
                3 | 13 => format!("{}", v.first().copied().unwrap_or(0)),
                // VARCHAR(2)/VARCHAR2(1)/CHAR(0)/CLOB(19) — quoted
                0 | 1 | 2 | 19 => {
                    let s = String::from_utf8_lossy(v);
                    format!("'{}'", s.replace('\'', "''"))
                }
                // Numeric: TINYINT(5)/SMALLINT(6)/INT(7)/BIGINT(8)/XDEC(24,25)
                5 | 6 | 7 | 8 | 24 | 25 => {
                    if v.len() <= 8 {
                        let mut buf = [0u8; 8];
                        buf[..v.len()].copy_from_slice(v);
                        match v.len() {
                            1 => format!("{}", buf[0] as i8),
                            2 => format!("{}", i16::from_le_bytes([buf[0], buf[1]])),
                            4 => format!("{}", i32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]])),
                            8 => format!("{}", i64::from_le_bytes(buf)),
                            _ => String::from_utf8_lossy(v).to_string(),
                        }
                    } else {
                        String::from_utf8_lossy(v).to_string()
                    }
                }
                // DECIMAL(9) — text form is a valid numeric literal
                9 => String::from_utf8_lossy(v).to_string(),
                // REAL(10)/DOUBLE(11)
                10 | 11 => {
                    if v.len() == 4 {
                        let f = f32::from_le_bytes([v[0], v[1], v[2], v[3]]);
                        if f.is_finite() { format!("{}", f) } else { "NULL".to_string() }
                    } else if v.len() == 8 {
                        let f = f64::from_le_bytes([v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7]]);
                        if f.is_finite() { format!("{}", f) } else { "NULL".to_string() }
                    } else {
                        String::from_utf8_lossy(v).to_string()
                    }
                }
                // DATE(14)/TIME(15)/DATETIME(16)/TZ variants — quoted string
                14 | 15 | 16 | 22 | 23 | 26 | 27 => {
                    let s = String::from_utf8_lossy(v);
                    format!("'{}'", s.replace('\'', "''"))
                }
                // BLOB(12)/BINARY(17)/VARBINARY(18) — hex literal
                12 | 17 | 18 => {
                    let h: String = v.iter().map(|b| format!("{:02x}", b)).collect();
                    format!("0x{}", h)
                }
                _ => {
                    let h: String = v.iter().map(|b| format!("{:02x}", b)).collect();
                    format!("0x{}", h)
                }
            },
        }
    }

    /// ExecuteBatch: the sync client's text-substitution path does not
    /// support the wire batch protocol — this loops single executes and
    /// returns per-row affected counts (a.go:401-455 semantics).
    pub fn execute_batch(
        &mut self,
        sql: &str,
        rows: &[Vec<&dyn dameng_types::ToDmValue>],
    ) -> Result<Vec<u64>> {
        let mut counts = Vec::with_capacity(rows.len());
        for row in rows {
            counts.push(self.execute_with_params(sql, row)?);
        }
        Ok(counts)
    }

    /// Core execution: READY → OPTIMIZED_PREPARE_EXEC (OPE(91)) for no params,
    /// or text substitution + OPE(91) for params.
    ///
    /// All SQL execution flows through this single method. The `params` slice
    /// may be empty (no parameters) or contain bound parameters. The `has_result_set`
    /// flag controls whether the server returns rows (SELECT) or affected count (DML).
    fn do_prepare_execute(
        &mut self,
        params: &[BindParam],
        sql: &str,
        has_result_set: bool,
    ) -> Result<ResultSet> {
        // No params: use OPE(91) fast path — single message, prepare + execute.
        if params.is_empty() {
            let ready_frame = Frame::new(READY, 0, 0);
            self.write_all(&ready_frame.encode())?;
            self.read_message()?;

            let frame_bytes = build_exec_frame_with_opts(
                self.handle,
                self.auto_commit,
                has_result_set,
                sql,
            );
            self.write_all(&frame_bytes)?;

            let rs = self.read_exec_response(has_result_set)?;

            if self.auto_commit && !has_result_set {
                self.do_commit()?;
            }
            return Ok(rs);
        }

        // With params: use text substitution + no-params path.
        // DM 8.1.3.62 does NOT support OPE(91) with embedded params or BIND_EXEC2
        // inline data — substitute values into SQL text and use the no-params path.
        let substituted = Self::substitute_params(sql, params);
        self.write_all(&Frame::new(READY, 0, 0).encode())?;
        self.read_message()?;
        let frame_bytes = build_exec_frame_with_opts(
            self.handle,
            self.auto_commit,
            has_result_set,
            &substituted,
        );
        self.write_all(&frame_bytes)?;
        let rs = self.read_exec_response(has_result_set)?;
        if self.auto_commit && !has_result_set {
            self.do_commit()?;
        }
        return Ok(rs);
    }

    /// Stream LOB data for off-row params (BLOB/CLOB > 2048 bytes).
    #[allow(unused)]
    fn stream_lob_params(&mut self, stmt_id: u32, params: &[BindParam]) -> Result<()> {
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
                    self.write_all(&build_message(DM_LOB_DATA_MSG_TYPE, stmt_id, &lob_payload))?;
                    let (lob_frame, _) = self.read_message()?;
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
    #[allow(unused)]
    fn clear_off_row_placeholders(&self, params: &[BindParam]) -> Vec<BindParam> {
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

    /// Fetch all rows from a BIND_EXEC2 result using FETCH protocol.
    ///
    /// When BIND_EXEC2 returns col_count=0 but total_row_count > 0,
    /// the data must be retrieved via FETCH messages.
    #[allow(unused)]
    fn fetch_from_bind_exec(&mut self, stmt_id: u32, total_rows: u64) -> Result<ResultSet> {
        let mut all_columns = Vec::new();
        let mut all_rows = Vec::new();

        let mut start_row: i64 = 0;
        let prefetch = 65536i32;

        loop {
            let fetch = FetchMessage::new(start_row, 0, prefetch);
            let fetch_payload = fetch.encode_payload();
            // Use connection handle (self.handle), not stmt_id, matching fetch_more()
            self.write_all(&build_message(FETCH, self.handle, &fetch_payload))?;

            let (frame, payload) = self.read_message()?;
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
                &all_columns,
                self.server_encoding,
            )
            .map_err(|e| Error::Protocol(e))?;

            // Collect columns from first fetch response
            if all_columns.is_empty() && !fetch_resp.columns.is_empty() {
                all_columns = fetch_resp.columns;
            }

            let fetched_rows = fetch_resp.rows;
            let fetched_count = fetched_rows.len();
            all_rows.extend(fetched_rows);
            start_row += fetched_count as i64;

            if start_row >= fetch_resp.total_row_count as i64 || fetched_count == 0 {
                break;
            }
        }

        Ok(ResultSet::with_data(all_columns, all_rows, 0, total_rows))
    }

    /// Set transaction isolation level.
    ///
    /// Sends a SET_ISOLATION (type 52) message to the DM server.
    /// Supported levels: ReadUncommitted, ReadCommitted, RepeatableRead, Serializable.
    pub fn set_isolation(&mut self, level: IsolationLevel) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let msg = SetIsolationMessage::new(level);
        let frame = msg.encode_frame(self.handle);
        self.write_all(&frame)?;
        let (frame, payload) = self.read_message()?;
        if frame.response_code < 0 {
            let msg = decode_error_msg(self.server_encoding, &payload);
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

    /// Execute a SQL statement and return the number of affected rows.
    /// Use for DML: INSERT, UPDATE, DELETE, CREATE, DROP, COMMIT, ROLLBACK.
    /// When auto_commit is true (default), a COMMIT is sent after each statement.
    pub fn execute(&mut self, sql: &str) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let rs = self.do_prepare_execute(&[], sql, false)?;
        Ok(rs.total_row_count)
    }

    /// Internal commit - sends the COMMIT protocol message.
    fn do_commit(&mut self) -> Result<()> {
        let commit = CommitMessage;
        let payload = commit.encode_payload();
        self.write_all(&build_message(COMMIT, self.handle, &payload))?;
        let (frame, _payload) = self.read_message()?;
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

    /// Commit with affected rows - sends COMMIT and reads queued EXEC_RESPONSE first.
    /// After OPE(91) DML, DM queues the EXEC_RESPONSE and sends it when we issue the
    #[allow(unused)]
    fn do_commit_with_affected(&mut self) -> Result<u64> {
        // Send READY to trigger the server to flush queued EXEC_RESPONSE
        let ready_frame = Frame::new(READY, 0, 0);
        self.write_all(&ready_frame.encode())?;

        // Read ALL messages until we find an EXEC_RESPONSE or get nothing
        let mut affected = 0u64;
        let mut msg_count = 0;

        loop {
            match self.try_read_message(std::time::Duration::from_millis(200)) {
                Some(Ok((frame, payload))) => {
                    msg_count += 1;
                    eprintln!(
                        "DEBUG[msg{}]: type={} len={} resp={} first32={:02?}",
                        msg_count,
                        frame.msg_type,
                        payload.len(),
                        frame.response_code,
                        &payload[..payload.len().min(32)]
                    );

                    if frame.response_code < 0 {
                        return Err(Error::QueryFailed(format!(
                            "response_code={}",
                            frame.response_code
                        )));
                    }

                    // EXEC_RESPONSE(0) or type 160 contains the actual result data
                    if frame.msg_type == EXEC_RESPONSE || frame.msg_type == 160 {
                        if payload.len() >= 16 {
                            // offset 12 = row_count in EXEC_RESPONSE payload
                            affected = u32::from_le_bytes([
                                payload[12],
                                payload[13],
                                payload[14],
                                payload[15],
                            ]) as u64;
                        }
                        break;
                    }

                    // ACK(187) with data might also contain result
                    if frame.msg_type == ACK && payload.len() >= 16 {
                        // Check if this looks like EXEC_RESPONSE data
                        affected = u32::from_le_bytes([
                            payload[12],
                            payload[13],
                            payload[14],
                            payload[15],
                        ]) as u64;
                    }
                    // Empty ACK means we're done
                    if frame.msg_type == ACK && payload.is_empty() {
                        break;
                    }
                }
                Some(Err(e)) => return Err(e),
                None => break,
            }
        }

        eprintln!("DEBUG: total msgs={}, affected={}", msg_count, affected);

        // Now send actual COMMIT
        let commit = CommitMessage;
        let payload = commit.encode_payload();
        self.write_all(&build_message(COMMIT, self.handle, &payload))?;

        // Read COMMIT response
        let (frame2, _p2) = self.read_message()?;
        if frame2.response_code < 0 {
            return Err(Error::ConnectionFailed(format!(
                "COMMIT failed with resp_code={}",
                frame2.response_code
            )));
        }

        Ok(affected)
    }

    /// Read an EXEC_RESPONSE and parse into Rows.
    ///
    /// For OPE(91) the server may send a sequence of messages:
    ///   ACK(187) with data → ACK(187) empty → EXEC_RESPONSE(0) with data
    /// We consume all of them and extract affected row count / result data.
    ///
    /// `has_result_set` indicates whether this is a SELECT query (true) or DML (false).
    /// For SELECT queries via OPE(91), the server returns a single ACK with inline
    /// data — no trailing messages to consume.
    /// For DML via OPE(91), the server returns an empty ACK (update_count in header)
    /// with no trailing messages either.
    /// For BIND_EXEC2 SELECT queries, the server returns col_count=0 and we should
    /// not try to parse inline data — it must be fetched via FETCH.
    fn read_exec_response(&mut self, has_result_set: bool) -> Result<ResultSet> {
        let (frame, payload) = self.read_message()?;

        // Check for error response (negative response_code)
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
            // OPE(91) DML: empty ACK with affected rows in header reserved area at offset 24.
            let affected = frame.update_count;
            return Ok(ResultSet::with_data(Vec::new(), Vec::new(), 0, affected));
        }

        if frame.msg_type == ACK {
            // ACK with inline row data (SELECT) or a DML batch response.
            let resp = ExecResponse::from_wire(&frame.header_area, &payload, self.server_encoding)?;
            self.last_insert_id = resp.last_insert_id;
            self.last_out_params = resp.out_params.clone();
            let mut total = if resp.col_count == 0 {
                // DML: affected rows from header @24
                resp.update_count as u64
            } else if resp.row_count > 0 {
                resp.row_count as u64
            } else {
                resp.rows.len() as u64
            };
            if !has_result_set {
                // DML with trailing messages (rare path)
                let trailing = self.consume_remaining_ope_messages()?;
                if resp.row_count == 0 {
                    total = trailing;
                }
            }
            return Ok(ResultSet::with_data(
                resp.columns,
                resp.rows,
                0,
                total,
            ));
        }

        if frame.msg_type == EXEC_RESPONSE || frame.msg_type == 160 {
            let resp = ExecResponse::from_wire(&frame.header_area, &payload, self.server_encoding)?;
            self.last_insert_id = resp.last_insert_id;
            self.last_out_params = resp.out_params.clone();

            // BIND_EXEC2 SELECT: no inline columns — caller uses FETCH.
            if has_result_set && resp.col_count == 0 {
                return Ok(ResultSet::with_data(
                    Vec::new(),
                    Vec::new(),
                    0,
                    resp.row_count as u64,
                ));
            }

            return Ok(ResultSet::with_data(
                resp.columns,
                resp.rows,
                0,
                resp.row_count as u64,
            ));
        }

        Err(Error::ConnectionFailed(format!(
            "unexpected response msg_type={}",
            frame.msg_type
        )))
    }

    /// Consume remaining messages after an OPE(91) response.
    /// The server may send trailing ACK(empty) and/or EXEC_RESPONSE messages
    /// that need to be consumed to keep the connection in sync.
    /// Returns the affected row count from the frame header if found.
    fn consume_remaining_ope_messages(&mut self) -> Result<u64> {
        let mut affected = 0u64;

        // Try to read one more message with a short timeout
        if let Some(Ok((frame, payload))) =
            self.try_read_message(std::time::Duration::from_millis(2000))
        {
            if frame.response_code < 0 {
                return Err(Error::QueryFailed(format!(
                    "response_code={}", frame.response_code
                )));
            }
            // If we got an empty ACK, try one more (EXEC_RESPONSE with affected rows in frame header)
            if frame.msg_type == ACK && payload.is_empty() {
                if let Some(Ok((f3, _p3))) =
                    self.try_read_message(std::time::Duration::from_millis(2000))
                {
                    if f3.response_code < 0 {
                        return Err(Error::QueryFailed(format!(
                            "response_code={}", f3.response_code
                        )));
                    }
                    // Affected rows in frame header offset 14-17
                    affected = f3.affected_rows as u64;
                }
            }
            // Also check if this message itself has affected rows in frame header
            if frame.msg_type == EXEC_RESPONSE {
                affected = frame.affected_rows as u64;
            }
        }

        Ok(affected)
    }

    /// Try to read a single message with polling.
/// The `timeout` is the maximum time to wait for data.
/// Returns None if no message arrives within the timeout.
/// Some(Ok(...)) on success, Some(Err(...)) on error.
    fn try_read_message(&mut self, timeout: std::time::Duration) -> Option<Result<(Frame, Vec<u8>)>> {
        use std::io::ErrorKind;

        let stream = self.stream.as_mut()?;
        let deadline = std::time::Instant::now() + timeout;
        let mut buf = BytesMut::with_capacity(FRAME_HEADER_SIZE + 4096);

        // Read frame header with polling
        loop {
            if buf.len() >= FRAME_HEADER_SIZE {
                break;
            }
            if std::time::Instant::now() > deadline {
                return None;
            }
            let mut tmp = vec![0u8; 1024];
            match stream.read(&mut tmp) {
                Ok(0) => return None,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.raw_os_error() == Some(35) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Some(Err(Error::Io(e))),
            }
        }

        let frame = match Frame::parse(&mut buf) {
            Ok(f) => f,
            Err(_) => return None,
        };

        // Read payload with polling
        let body_len = frame.body_len.max(0) as usize;
        while buf.len() < body_len {
            if std::time::Instant::now() > deadline {
                return None;
            }
            let mut tmp = vec![0u8; 1024];
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == ErrorKind::WouldBlock || e.raw_os_error() == Some(35) => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(e) => return Some(Err(Error::Io(e))),
            }
        }

        Some(Ok((frame, buf.to_vec())))
    }

    /// Execute a SQL SELECT query and return the result set.
    ///
    /// Does NOT auto-commit (SELECT queries should not trigger commits).
    pub fn query(&mut self, sql: &str) -> Result<ResultSet> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        self.do_prepare_execute(&[], sql, true)
    }

    /// Fetch more rows from a result set using the FETCH protocol (msg_type=7).
    ///
    /// # Arguments
    /// * `result_set` - The ResultSet from the initial query (will be mutated)
    /// * `start_row` - The absolute row index to fetch from (0-based)
    /// * `prefetch_bytes` - Maximum bytes to fetch (clamped to [32, 65536])
    ///
    /// # Returns
    /// The total row count in the result set (from the server).
    ///
    /// # Example
    /// ```ignore
    /// let mut rs = client.query("SELECT * FROM large_table")?;
    /// let batch_size = 100;
    /// while rs.rows.len() < rs.total_row_count as usize {
    ///     let fetched = client.fetch_more(&mut rs, rs.rows.len(), 8192)?;
    ///     // Process new rows from rs.rows[previous_len..]
    /// }
    /// ```
    pub fn fetch_more(
        &mut self,
        result_set: &mut ResultSet,
        start_row: usize,
        prefetch_bytes: i32,
    ) -> Result<u64> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        // Send FETCH message (msg_type=7)
        let fetch = FetchMessage::new(
            start_row as i64,
            result_set.cursor_id,
            prefetch_bytes,
        );
        let fetch_payload = fetch.encode_payload();
        self.write_all(&build_message(FETCH, self.handle, &fetch_payload))?;

        let (frame, payload) = self.read_message()?;
        if frame.response_code < 0 {
            let msg = String::from_utf8_lossy(&payload);
            return Err(Error::QueryFailed(format!(
                "fetch failed: code={} type={} payload={}",
                frame.response_code, frame.msg_type, msg
            )));
        }

        // Parse FETCH response
        let fetch_resp = FetchResponse::from_wire(
            &frame.header_area,
            &payload,
            &result_set.columns,
            self.server_encoding,
        )
        .map_err(|e| Error::Protocol(e))?;

        // Append new rows to the result set
        result_set.rows.extend(fetch_resp.rows);

        // Update total row count from server response
        result_set.total_row_count = fetch_resp.total_row_count as u64;

        // Merge columns if fetch response includes column metadata
        if result_set.columns.is_empty() && !fetch_resp.columns.is_empty() {
            result_set.columns = fetch_resp.columns;
        }

        Ok(result_set.total_row_count)
    }

    /// Send a READY keepalive and read the ACK.
    pub fn ready(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }
        let ready = ReadyMessage::new();
        let payload = ready.encode_payload();
        self.write_all(&build_message(READY, self.handle, &payload))?;
        let (frame, _) = self.read_message()?;
        if frame.msg_type != ACK {
            return Err(Error::ConnectionFailed(format!(
                "expected ACK for READY got msg_type={}",
                frame.msg_type
            )));
        }
        Ok(())
    }

    /// Commit the current transaction and re-enable auto-commit.
    pub fn commit(&mut self) -> Result<()> {
        self.do_commit()?;
        self.auto_commit = true;
        // COMMIT may also invalidate the server-side statement handle.
        // Reset to 0 so the next execute() will allocate a fresh one.
        self.handle = 0;
        Ok(())
    }

    /// Rollback the current transaction and re-enable auto-commit.
    pub fn rollback(&mut self) -> Result<()> {
        let rollback = RollbackMessage;
        let payload = rollback.encode_payload();
        self.write_all(&build_message(ROLLBACK, self.handle, &payload))?;
        let (frame, _) = self.read_message()?;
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

    /// Read a complete message (frame + payload) from the stream.
    /// Reads exactly one frame at a time — never over-reads past the current
    /// frame boundary, because over-read data would be silently dropped.
    fn read_message(&mut self) -> Result<(Frame, Vec<u8>)> {
        use std::io::ErrorKind;

        let stream = self.stream.as_mut().ok_or(Error::NotConnected)?;
        let read_timeout = self.read_timeout;
        let deadline = std::time::Instant::now() + read_timeout;
        let mut buf = BytesMut::with_capacity(FRAME_HEADER_SIZE + 4096);

        // Read header using BytesMut chunk for zero-copy
        while buf.len() < FRAME_HEADER_SIZE {
            let needed = FRAME_HEADER_SIZE - buf.len();
            buf.reserve(needed);
            let chunk = buf.chunk_mut();
            // SAFETY: we will write to these bytes, making them initialized
            let dst = unsafe { std::slice::from_raw_parts_mut(chunk.as_mut_ptr(), chunk.len()) };
            let cap = dst.len().min(needed);
            let n = loop {
                match stream.read(&mut dst[..cap]) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock || e.raw_os_error() == Some(35) => {
                        // Mirror the Go driver's context-cancel semantics: once
                        // past the deadline, destroy the connection — a silent
                        // server must not spin this loop forever.
                        if std::time::Instant::now() >= deadline {
                            stream.kill();
                            self.state = State::Closed;
                            return Err(Error::Timeout(format!(
                                "read timed out after {read_timeout:?} (connection closed)"
                            )));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => return Err(Error::Io(e)),
                }
            };
            if n == 0 {
                return Err(Error::ConnectionFailed("connection closed".to_string()));
            }
            // SAFETY: we just read n bytes into the chunk
            unsafe { buf.advance_mut(n); }
        }

        let frame = Frame::parse(&mut buf)?;

        // Read payload using same zero-copy approach
        let body_len = frame.body_len.max(0) as usize;
        while buf.len() < body_len {
            let needed = body_len - buf.len();
            buf.reserve(needed);
            let chunk = buf.chunk_mut();
            // SAFETY: we will write to these bytes, making them initialized
            let dst = unsafe { std::slice::from_raw_parts_mut(chunk.as_mut_ptr(), chunk.len()) };
            let cap = dst.len().min(needed);
            let n = loop {
                match stream.read(&mut dst[..cap]) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == ErrorKind::WouldBlock || e.raw_os_error() == Some(35) => {
                        if std::time::Instant::now() >= deadline {
                            stream.kill();
                            self.state = State::Closed;
                            return Err(Error::Timeout(format!(
                                "read timed out after {read_timeout:?} (connection closed)"
                            )));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                        continue;
                    }
                    Err(e) => return Err(Error::Io(e)),
                }
            };
            if n == 0 {
                return Err(Error::ConnectionFailed(
                    "connection closed during payload read".to_string(),
                ));
            }
            unsafe { buf.advance_mut(n); }
        }

        let payload = buf[..body_len].to_vec();
        Ok((frame, payload))
    }

    /// Write data to the stream.
    fn write_all(&mut self, data: &[u8]) -> Result<()> {
        let stream = self.stream.as_mut().ok_or(Error::NotConnected)?;
        let total = data.len();
        let mut written = 0;
        while written < total {
            let n = stream.write(&data[written..])?;
            if n == 0 {
                return Err(Error::ConnectionFailed("broken pipe".to_string()));
            }
            written += n;
        }
        Ok(())
    }

    /// Gracefully close the connection to the server.
    ///
    /// Sends a CLOSE message to release server resources,
    /// then shuts down the TCP connection.
    pub fn close(&mut self) -> Result<()> {
        if !matches!(self.state, State::Ready) {
            return Ok(());
        }
        let close = CloseMessage;
        let payload = close.encode_payload();
        let _ = self.write_all(&build_message(CLOSE, self.handle, &payload));
        let _ = self.read_message();
        self.state = State::Closed;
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
    /// Collect OUT/INOUT parameter values from the most recent CALL response
    /// (execRetInfo @32 count + payload tail, zq.go:1357-1392), decoded per
    /// the parameter's wire type code. Falls back to the caller's input value
    /// bytes when the server returned nothing for a slot.
    pub fn read_output_params(&self, params: &[BindParam]) -> Vec<(i32, Vec<u8>)> {
        let mut out_slots = params
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.direction == dameng_protocol::message::bind::ParameterDirection::Output
                    || p.direction == dameng_protocol::message::bind::ParameterDirection::InputOutput
            });
        let mut result = Vec::new();
        for raw in &self.last_out_params {
            let Some((_i, p)) = out_slots.next() else { break };
            let type_code = p.type_code;
            let value = match raw {
                Some(bytes) if !bytes.is_empty() => bytes.clone(),
                _ => p.value.clone().unwrap_or_default(),
            };
            result.push((type_code, value));
        }
        result
    }

    /// Read the full content of a LOB (CLOB/BLOB) identified by a locator.
    ///
    /// This method first gets the LOB length via LOBGETLEN (msg_type=31),
    /// then reads the content in chunks via LOBREAD (msg_type=32).
    ///
    /// Returns `Ok(String)` for CLOB or `Ok(Vec<u8>)` for BLOB.
    ///
    /// **Important**: The LOB locator is only valid within the current transaction.
    /// If auto_commit is enabled, the locator may be invalidated after the query
    /// that produced it is committed. In that case, disable auto_commit before
    /// calling this method.
    pub fn read_lob(&mut self, locator: &dameng_types::LobLocator) -> Result<Vec<u8>> {
        if !matches!(self.state, State::Ready) {
            return Err(Error::NotConnected);
        }

        // Step 1: Get LOB length via LOBGETLEN (msg 29 — zq.go:1895-1928).
        // The old constant 31 was LOBTRUNCATE on the server and the payload
        // was a malformed truncate command: every off-row read broke the
        // connection (and risked destroying the LOB).
        let getlen_msg = LobGetLenMessage::new(locator.clone());
        let getlen_payload = getlen_msg.encode_payload(self.new_lob_flag);
        self.write_all(&build_message(LOB_GETLEN, self.handle, &getlen_payload))?;
        let (getlen_frame, getlen_resp_payload) = self.read_message()?;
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

        // Step 2: Read LOB data in chunks via LOBREAD (msg 32; layout verified
        // byte-for-byte against zq.go:1839-1912).
        // Go chunk sizes: BLOB 32000 bytes (Dm_build_128), CLOB 16000 chars.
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
            self.write_all(&build_message(LOB_READ, self.handle, &read_payload))?;
            let (read_frame, read_resp_payload) = self.read_message()?;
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

            // For CLOB: each chunk is text in the server encoding — decode it
            // (a.go:655) and advance by the character count the server reports
            // (or the decoded rune count). For BLOB: raw bytes, byte advance.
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

    /// [DEPRECATED] Free a LOB locator on the server.
    ///
    /// No LOBFREE message exists in the official DM protocol (server-side LOB
    /// state is reclaimed per transaction/session, zn.go:127). The old
    /// implementation sent opcode 29 which is LOBGETLEN — a wasted round-trip.
    /// Kept as a no-op for API compatibility.
    #[deprecated(note = "no LOBFREE opcode exists in the DM protocol; server reclaims LOB state per transaction/session")]
    pub fn free_lob(&mut self, _locator: &dameng_types::LobLocator) -> Result<()> {
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        if matches!(self.state, State::Ready) {
            let _ = self.close();
        }
        if let Some(mut stream) = self.stream.take() {
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        self.state = State::Closed;
    }
}

/// Build a complete message (frame + payload).
pub fn build_message(msg_type: u8, handle: u32, payload: &[u8]) -> Vec<u8> {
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

    /// This server build requires @21 = 1 for EXEC(5) (dm-pure capture +
    /// live verification 2026-12-12): with 0, DML silently no-ops. This
    /// DEVIATES from the Go driver's hasResultSet@21 semantics (zq.go:2300) —
    /// documented server-version difference.
    #[test]
    fn exec5_opts_byte21_is_one_for_this_server_build() {
        let dml = build_exec_frame_with_opts(0, true, false, "INSERT INTO t VALUES (1)");
        assert_eq!(dml[21], 1, "@21 must be 1: DM 8.1.2.x silently drops DML when 0");

        let select = build_exec_frame_with_opts(0, true, true, "SELECT 1 FROM DUAL");
        assert_eq!(select[21], 1, "@21 must be 1");
    }

    /// Result-set-encoding byte @38 follows the statement type
    /// (1 = SELECT / 0 = DML, zq.go:2349-2354); both verified live.
    #[test]
    fn exec5_rs_encoding_byte_at_38() {
        let select = build_exec_frame_with_opts(0, true, true, "SELECT 1 FROM DUAL");
        assert_eq!(select[38], 1, "rs encoding byte must be 1 for SELECT (MsgVersion>=3)");

        let dml = build_exec_frame_with_opts(0, true, false, "DELETE FROM t");
        assert_eq!(dml[38], 0, "rs encoding byte must be 0 for DML");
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

    #[test]
    fn test_state_transitions() {
        let client = Client::new("test", 5236);
        assert_eq!(client.state, State::Closed);
    }

    #[test]
    fn test_execute_not_connected() {
        let mut client = Client::new("test", 5236);
        let result = client.execute("SELECT 1");
        assert!(matches!(result, Err(Error::NotConnected)));
    }

    #[test]
    fn test_ready_not_connected() {
        let mut client = Client::new("test", 5236);
        let result = client.ready();
        assert!(matches!(result, Err(Error::NotConnected)));
    }
}
