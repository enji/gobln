//! Minimal parameterized-query-only PostgreSQL client wrapper built on `tokio-postgres`.
//!
//! No ORM, no compile-time database macros, and no SQL string-interpolation helpers.
//! Every query method accepts `(sql: &str, params: &[&(dyn ToSql + Sync)])`.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use tokio::task::JoinHandle;
use tokio_postgres::NoTls;
pub use tokio_postgres::Row;
pub use tokio_postgres::types::{FromSql, ToSql};

/// Error returned by [`PgClient`] operations.
#[derive(Debug)]
pub enum PgError {
    /// Invalid or empty connection configuration / DSN.
    Config(String),
    /// Failure establishing a PostgreSQL connection.
    Connect(tokio_postgres::Error),
    /// Failure executing a parameterized query or statement.
    Query(tokio_postgres::Error),
}

impl fmt::Display for PgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "postgres config error: {msg}"),
            Self::Connect(err) => write!(f, "postgres connect error: {err}"),
            Self::Query(err) => write!(f, "postgres query error: {err}"),
        }
    }
}

impl StdError for PgError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Config(_) => None,
            Self::Connect(err) | Self::Query(err) => Some(err),
        }
    }
}

impl From<tokio_postgres::Error> for PgError {
    fn from(err: tokio_postgres::Error) -> Self {
        Self::Query(err)
    }
}

/// Minimal async PostgreSQL client exposing parameterized queries only.
pub struct PgClient {
    client: tokio_postgres::Client,
    _connection_task: JoinHandle<()>,
}

impl PgClient {
    /// Connects to PostgreSQL using `NoTls` and spawns the background connection driver task.
    pub async fn connect(dsn: &str) -> Result<Self, PgError> {
        let trimmed = dsn.trim();
        if trimmed.is_empty() {
            return Err(PgError::Config("DSN must not be empty".to_string()));
        }
        let (client, connection) = tokio_postgres::connect(trimmed, NoTls)
            .await
            .map_err(PgError::Connect)?;
        let connection_task = tokio::spawn(async move {
            if let Err(err) = connection.await {
                eprintln!("gobln-rt-postgres connection error: {err}");
            }
        });
        Ok(Self {
            client,
            _connection_task: connection_task,
        })
    }

    /// Executes a parameterized query and returns all matching rows.
    pub async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.client.query(sql, params).await.map_err(PgError::Query)
    }

    /// Executes a parameterized query and requires exactly one row.
    pub async fn query_one(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgError> {
        self.client
            .query_one(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized query returning zero or one row.
    pub async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgError> {
        self.client
            .query_opt(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized statement and returns the number of affected rows.
    pub async fn execute(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, PgError> {
        self.client
            .execute(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Starts a PostgreSQL transaction using parameterized queries only.
    pub async fn begin(&mut self) -> Result<PgTransaction<'_>, PgError> {
        let tx = self.client.transaction().await.map_err(PgError::Query)?;
        Ok(PgTransaction { inner: tx })
    }

    /// Returns `true` if the underlying PostgreSQL connection has been closed or dropped.
    pub fn is_closed(&self) -> bool {
        self.client.is_closed()
    }
}

/// Active PostgreSQL transaction exposing parameterized queries only.
///
/// Dropping a `PgTransaction` without calling [`PgTransaction::commit`] rolls it back
/// automatically via `tokio-postgres`.
pub struct PgTransaction<'a> {
    inner: tokio_postgres::Transaction<'a>,
}

impl<'a> PgTransaction<'a> {
    /// Executes a parameterized query within this transaction and returns all matching rows.
    pub async fn query(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, PgError> {
        self.inner.query(sql, params).await.map_err(PgError::Query)
    }

    /// Executes a parameterized query within this transaction and requires exactly one row.
    pub async fn query_one(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Row, PgError> {
        self.inner
            .query_one(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized query within this transaction returning zero or one row.
    pub async fn query_opt(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, PgError> {
        self.inner
            .query_opt(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Executes a parameterized statement within this transaction and returns affected row count.
    pub async fn execute(
        &self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<u64, PgError> {
        self.inner
            .execute(sql, params)
            .await
            .map_err(PgError::Query)
    }

    /// Commits this transaction, consuming it.
    pub async fn commit(self) -> Result<(), PgError> {
        self.inner.commit().await.map_err(PgError::Query)
    }

    /// Rolls back this transaction, consuming it.
    pub async fn rollback(self) -> Result<(), PgError> {
        self.inner.rollback().await.map_err(PgError::Query)
    }
}

// ===== Synchronous C ABI (`libgobln_rt_postgres.a`) =====

/// RC-managed PostgreSQL handle matching the indirect-drop layout (`RcKind::ManagedPtr = 6`):
/// `[rc: i64 (+0), _pad: i64 (+8), payload: *mut PgHandle (+16), drop_fn (+24)]`.
#[repr(C)]
struct GobPg {
    rc: i64,
    _pad: i64,
    payload: *mut PgHandle,
    drop_fn: extern "C" fn(*mut u8),
}

struct PgHandle {
    client: PgClient,
    rt: tokio::runtime::Runtime,
    cache_key: Option<String>,
    in_tx: AtomicBool,
}

fn pg_cache() -> &'static Mutex<HashMap<String, Vec<PgHandle>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<PgHandle>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Evaluates whether a cached connection can be reused, needs a rollback, or must be reconnected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CachedPgAction {
    Reuse,
    RollbackThenReuse,
    Reconnect,
}

fn classify_cached_pg(is_closed: bool, in_tx: bool) -> CachedPgAction {
    if is_closed {
        CachedPgAction::Reconnect
    } else if in_tx {
        CachedPgAction::RollbackThenReuse
    } else {
        CachedPgAction::Reuse
    }
}

fn pg_best_effort_rollback(handle: &PgHandle) -> bool {
    handle.rt.block_on(handle.client.execute("ROLLBACK", &[])).is_ok()
}

extern "C" fn gob_pg_drop_payload(raw: *mut u8) {
    if raw.is_null() {
        return;
    }
    let handle = unsafe { *Box::from_raw(raw as *mut PgHandle) };
    if let Some(ref key) = handle.cache_key {
        if handle.in_tx.swap(false, Ordering::SeqCst) {
            let _ = pg_best_effort_rollback(&handle);
        }
        if !handle.client.is_closed()
            && let Ok(mut map) = pg_cache().lock()
        {
            map.entry(key.clone()).or_default().push(handle);
        }
    }
}

#[cfg(not(test))]
unsafe extern "C" {
    fn gob_alloc(size: usize) -> *mut u8;
    fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8;
    fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8;
    fn gob_vec_new(elem_size: i64, cap: i64) -> *mut u8;
    fn gob_vec_len(v: *const u8) -> i64;
    fn gob_vec_get_raw(v: *const u8, idx: i64) -> i64;
    fn gob_vec_push64(v: *mut u8, val: i64) -> *mut u8;
    fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> !;
}

#[cfg(test)]
mod ffi_stubs {
    use std::cell::RefCell;

    #[repr(C)]
    pub struct TestStr(pub String);
    #[repr(C)]
    pub struct TestVec(pub Vec<i64>);

    thread_local! {
        static ALLOCS: RefCell<Vec<(*mut u8, std::alloc::Layout)>> = const { RefCell::new(Vec::new()) };
    }

    pub unsafe fn gob_alloc(size: usize) -> *mut u8 {
        let layout = std::alloc::Layout::from_size_align(size.max(16), 16).unwrap();
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        ALLOCS.with(|a| a.borrow_mut().push((ptr, layout)));
        ptr
    }

    pub unsafe fn gob_str_from_utf8_raw(ptr: *const u8, len: usize) -> *mut u8 {
        let bytes = if ptr.is_null() || len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(ptr, len) }
        };
        let s = String::from_utf8_lossy(bytes).into_owned();
        Box::into_raw(Box::new(TestStr(s))) as *mut u8
    }

    pub unsafe fn gob_str_raw_data(s: *const u8, out_len: *mut usize) -> *const u8 {
        if s.is_null() {
            unsafe { *out_len = 0 };
            return std::ptr::null();
        }
        let ts = unsafe { &*(s as *const TestStr) };
        unsafe { *out_len = ts.0.len() };
        ts.0.as_ptr()
    }

    pub unsafe fn gob_vec_new(_elem_size: i64, cap: i64) -> *mut u8 {
        Box::into_raw(Box::new(TestVec(Vec::with_capacity(cap.max(0) as usize)))) as *mut u8
    }

    pub unsafe fn gob_vec_len(v: *const u8) -> i64 {
        if v.is_null() {
            return 0;
        }
        unsafe { (*(v as *const TestVec)).0.len() as i64 }
    }

    pub unsafe fn gob_vec_get_raw(v: *const u8, idx: i64) -> i64 {
        unsafe { (&(*(v as *const TestVec)).0)[idx as usize] }
    }

    pub unsafe fn gob_vec_push64(v: *mut u8, val: i64) -> *mut u8 {
        unsafe { (*(v as *mut TestVec)).0.push(val) };
        v
    }

    pub unsafe fn gob_contract_trap(msg_ptr: *const u8, msg_len: i64) -> ! {
        let bytes = unsafe { std::slice::from_raw_parts(msg_ptr, msg_len.max(0) as usize) };
        let msg = std::str::from_utf8(bytes).unwrap_or("trap");
        panic!("{msg}");
    }
}

#[cfg(test)]
use ffi_stubs::{
    gob_alloc, gob_contract_trap, gob_str_from_utf8_raw, gob_str_raw_data, gob_vec_get_raw,
    gob_vec_len, gob_vec_new, gob_vec_push64,
};

const RC_TAG_STRING: i64 = (3 + 1) << 32; // RcKind::WithDataAt12 = 3
const RC_TAG_VEC: i64 = (1 + 1) << 32; // RcKind::Vec = 1

#[inline]
fn trap(msg: &str) -> ! {
    unsafe { gob_contract_trap(msg.as_ptr(), msg.len() as i64) }
}

#[inline]
fn write_err(out_err: *mut *mut u8, msg: &str) {
    if !out_err.is_null() {
        unsafe {
            *out_err = gob_str_from_utf8_raw(msg.as_ptr(), msg.len());
        }
    }
}

#[inline]
unsafe fn read_gob_str<'a>(s: *const u8) -> Result<&'a str, String> {
    if s.is_null() {
        return Ok("");
    }
    let mut len: usize = 0;
    let ptr = unsafe { gob_str_raw_data(s, &mut len) };
    if ptr.is_null() || len == 0 {
        return Ok("");
    }
    let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes)
        .map_err(|_| "invalid UTF-8 string passed to postgres runtime".to_string())
}

enum OwnedPgParam {
    Null,
    Bool(bool),
    I64(i64),
    F64(f64),
    Text(String),
}

impl OwnedPgParam {
    fn as_to_sql(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Null => &None::<String>,
            Self::Bool(b) => b,
            Self::I64(i) => i,
            Self::F64(f) => f,
            Self::Text(s) => s,
        }
    }
}

fn parse_pg_param(encoded: &str) -> Result<OwnedPgParam, String> {
    if encoded.is_empty() || encoded == "n" {
        return Ok(OwnedPgParam::Null);
    }
    let mut chars = encoded.chars();
    let tag = chars.next().unwrap();
    let rest = &encoded[tag.len_utf8()..];
    match tag {
        's' => Ok(OwnedPgParam::Text(rest.to_string())),
        'i' => rest
            .parse::<i64>()
            .map(OwnedPgParam::I64)
            .map_err(|_| format!("invalid integer postgres param: `{rest}`")),
        'f' => rest
            .parse::<f64>()
            .map(OwnedPgParam::F64)
            .map_err(|_| format!("invalid float postgres param: `{rest}`")),
        'b' => match rest {
            "1" | "true" => Ok(OwnedPgParam::Bool(true)),
            "0" | "false" => Ok(OwnedPgParam::Bool(false)),
            _ => Err(format!("invalid bool postgres param: `{rest}`")),
        },
        _ => Err(format!(
            "invalid postgres param tag in `{encoded}` (expected n, s<text>, i<i64>, f<f64>, b1/b0)"
        )),
    }
}

unsafe fn read_pg_params(params_vec: *const u8) -> Result<Vec<OwnedPgParam>, String> {
    if params_vec.is_null() {
        return Ok(Vec::new());
    }
    let n = unsafe { gob_vec_len(params_vec) };
    if n <= 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(n as usize);
    for i in 0..n {
        let raw = unsafe { gob_vec_get_raw(params_vec, i) } as usize as *const u8;
        let s = unsafe { read_gob_str(raw) }?;
        out.push(parse_pg_param(s)?);
    }
    Ok(out)
}

fn pg_cell_to_string(row: &Row, idx: usize) -> Result<String, PgError> {
    use tokio_postgres::types::Type;
    let ty = row.columns()[idx].type_();
    let s = match *ty {
        Type::BOOL => row
            .try_get::<_, Option<bool>>(idx)
            .map_err(PgError::Query)?
            .map(|b| if b { "true" } else { "false" }.to_string())
            .unwrap_or_default(),
        Type::INT2 => row
            .try_get::<_, Option<i16>>(idx)
            .map_err(PgError::Query)?
            .map(|v| v.to_string())
            .unwrap_or_default(),
        Type::INT4 => row
            .try_get::<_, Option<i32>>(idx)
            .map_err(PgError::Query)?
            .map(|v| v.to_string())
            .unwrap_or_default(),
        Type::INT8 => row
            .try_get::<_, Option<i64>>(idx)
            .map_err(PgError::Query)?
            .map(|v| v.to_string())
            .unwrap_or_default(),
        Type::FLOAT4 => row
            .try_get::<_, Option<f32>>(idx)
            .map_err(PgError::Query)?
            .map(|v| v.to_string())
            .unwrap_or_default(),
        Type::FLOAT8 => row
            .try_get::<_, Option<f64>>(idx)
            .map_err(PgError::Query)?
            .map(|v| v.to_string())
            .unwrap_or_default(),
        _ => row
            .try_get::<_, Option<String>>(idx)
            .map_err(PgError::Query)?
            .unwrap_or_default(),
    };
    Ok(s)
}

#[inline]
unsafe fn borrow_pg<'a>(ptr: *const u8, out_err: *mut *mut u8) -> Option<&'a PgHandle> {
    if ptr.is_null() {
        write_err(out_err, "null PostgreSQL handle");
        return None;
    }
    let hdr = ptr as *const GobPg;
    let payload = unsafe { (*hdr).payload };
    if payload.is_null() {
        write_err(out_err, "PostgreSQL handle is already closed");
        return None;
    }
    Some(unsafe { &*payload })
}

fn wrap_pg_handle(handle: PgHandle) -> *mut u8 {
    let hdr = unsafe { gob_alloc(std::mem::size_of::<GobPg>()) as *mut GobPg };
    let payload = Box::into_raw(Box::new(handle));
    unsafe {
        (*hdr).rc = 1;
        (*hdr)._pad = 0;
        (*hdr).payload = payload;
        (*hdr).drop_fn = gob_pg_drop_payload;
    }
    hdr as *mut u8
}

fn open_pg_handle(dsn: &str, cache_key: Option<String>, out_err: *mut *mut u8) -> *mut u8 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            write_err(out_err, &format!("postgres runtime init failed: {e}"));
            return std::ptr::null_mut();
        }
    };
    let client = match rt.block_on(PgClient::connect(dsn)) {
        Ok(c) => c,
        Err(e) => {
            write_err(out_err, &e.to_string());
            return std::ptr::null_mut();
        }
    };
    wrap_pg_handle(PgHandle {
        client,
        rt,
        cache_key,
        in_tx: AtomicBool::new(false),
    })
}

/// Connects to PostgreSQL using an internal Tokio runtime and returns an RC-managed handle.
/// Returns non-null handle on success, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_connect(dsn: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let dsn_str = match unsafe { read_gob_str(dsn) } {
        Ok(s) => s,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    open_pg_handle(dsn_str, None, out_err)
}

/// Connects or reuses a cached PostgreSQL handle keyed by trimmed `dsn`.
/// Auto-rolls back leftover transactions and reconnects once if a cached connection is closed.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_connect_cached(dsn: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let dsn_str = match unsafe { read_gob_str(dsn) } {
        Ok(s) => s.trim(),
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    if dsn_str.is_empty() {
        write_err(out_err, "postgres config error: DSN must not be empty");
        return std::ptr::null_mut();
    }
    let cached = pg_cache()
        .lock()
        .ok()
        .and_then(|mut map| map.get_mut(dsn_str).and_then(Vec::pop));
    if let Some(handle) = cached {
        let was_tx = handle.in_tx.swap(false, Ordering::SeqCst);
        match classify_cached_pg(handle.client.is_closed(), was_tx) {
            CachedPgAction::Reuse => return wrap_pg_handle(handle),
            CachedPgAction::RollbackThenReuse => {
                if pg_best_effort_rollback(&handle) && !handle.client.is_closed() {
                    return wrap_pg_handle(handle);
                }
                drop(handle);
            }
            CachedPgAction::Reconnect => {
                drop(handle);
            }
        }
    }
    open_pg_handle(dsn_str, Some(dsn_str.to_string()), out_err)
}

/// Executes a parameterized SQL statement on `db`.
/// Returns affected row count (`>= 0`) on success, or `-1` with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_execute(
    db: *const u8,
    sql: *const u8,
    params: *const u8,
    out_err: *mut *mut u8,
) -> i64 {
    let Some(handle) = (unsafe { borrow_pg(db, out_err) }) else {
        return -1;
    };
    let sql_str = match unsafe { read_gob_str(sql) } {
        Ok(s) => s,
        Err(e) => {
            write_err(out_err, &e);
            return -1;
        }
    };
    let owned = match unsafe { read_pg_params(params) } {
        Ok(v) => v,
        Err(e) => {
            write_err(out_err, &e);
            return -1;
        }
    };
    let refs: Vec<&(dyn ToSql + Sync)> = owned.iter().map(OwnedPgParam::as_to_sql).collect();
    match handle.rt.block_on(handle.client.execute(sql_str, &refs)) {
        Ok(affected) => affected as i64,
        Err(e) => {
            write_err(out_err, &e.to_string());
            -1
        }
    }
}

/// Executes a parameterized SQL query on `db`, returning `Vec[Vec[String]]` rows.
/// Returns non-null vector on success, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_query(
    db: *const u8,
    sql: *const u8,
    params: *const u8,
    out_err: *mut *mut u8,
) -> *mut u8 {
    let Some(handle) = (unsafe { borrow_pg(db, out_err) }) else {
        return std::ptr::null_mut();
    };
    let sql_str = match unsafe { read_gob_str(sql) } {
        Ok(s) => s,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let owned = match unsafe { read_pg_params(params) } {
        Ok(v) => v,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let refs: Vec<&(dyn ToSql + Sync)> = owned.iter().map(OwnedPgParam::as_to_sql).collect();
    let rows = match handle.rt.block_on(handle.client.query(sql_str, &refs)) {
        Ok(r) => r,
        Err(e) => {
            write_err(out_err, &e.to_string());
            return std::ptr::null_mut();
        }
    };

    let mut outer = unsafe { gob_vec_new(8 | RC_TAG_VEC, rows.len() as i64) };
    if outer.is_null() {
        trap("gobln runtime trap: postgres query vector allocation failed\n");
    }
    for row in &rows {
        let ncols = row.columns().len();
        let mut inner = unsafe { gob_vec_new(8 | RC_TAG_STRING, ncols as i64) };
        for c in 0..ncols {
            let cell = match pg_cell_to_string(row, c) {
                Ok(s) => s,
                Err(e) => {
                    write_err(out_err, &e.to_string());
                    return std::ptr::null_mut();
                }
            };
            let s = unsafe { gob_str_from_utf8_raw(cell.as_ptr(), cell.len()) };
            inner = unsafe { gob_vec_push64(inner, s as usize as i64) };
        }
        outer = unsafe { gob_vec_push64(outer, inner as usize as i64) };
    }
    outer
}

fn pg_tx_stmt(db: *const u8, stmt: &str, out_err: *mut *mut u8) -> i64 {
    let Some(handle) = (unsafe { borrow_pg(db, out_err) }) else {
        return -1;
    };
    match handle.rt.block_on(handle.client.execute(stmt, &[])) {
        Ok(_) => {
            match stmt {
                "BEGIN" => handle.in_tx.store(true, Ordering::SeqCst),
                "COMMIT" | "ROLLBACK" => handle.in_tx.store(false, Ordering::SeqCst),
                _ => {}
            }
            0
        }
        Err(e) => {
            write_err(out_err, &e.to_string());
            -1
        }
    }
}

/// Begins a PostgreSQL transaction (`BEGIN`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_begin(db: *const u8, out_err: *mut *mut u8) -> i64 {
    pg_tx_stmt(db, "BEGIN", out_err)
}

/// Commits the active PostgreSQL transaction (`COMMIT`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_commit(db: *const u8, out_err: *mut *mut u8) -> i64 {
    pg_tx_stmt(db, "COMMIT", out_err)
}

/// Rolls back the active PostgreSQL transaction (`ROLLBACK`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_rollback(db: *const u8, out_err: *mut *mut u8) -> i64 {
    pg_tx_stmt(db, "ROLLBACK", out_err)
}

/// Closes a PostgreSQL handle early (idempotent; safe if RC drop runs afterwards).
#[unsafe(no_mangle)]
pub extern "C" fn gob_pg_close(db: *mut u8) {
    if db.is_null() {
        return;
    }
    unsafe {
        let hdr = db as *mut GobPg;
        let payload = (*hdr).payload;
        if !payload.is_null() {
            (*hdr).payload = std::ptr::null_mut();
            gob_pg_drop_payload(payload as *mut u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_std_error<E: StdError>(_: &E) {}

    #[test]
    fn pg_error_display_and_std_error_impl() {
        let err = PgError::Config("DSN must not be empty".to_string());
        assert_std_error(&err);
        assert_eq!(err.to_string(), "postgres config error: DSN must not be empty");
        assert!(err.source().is_none());
    }

    #[tokio::test]
    async fn connect_rejects_empty_and_malformed_dsn() {
        let empty = PgClient::connect("").await;
        assert!(matches!(empty, Err(PgError::Config(_))));

        let malformed = PgClient::connect("not-a-valid-dsn://[bad").await;
        assert!(matches!(malformed, Err(PgError::Connect(_))));
    }

    #[test]
    fn parameterized_signatures_compile_with_mixed_params() {
        async fn _check_signatures(client: &PgClient) -> Result<(), PgError> {
            let params: &[&(dyn ToSql + Sync)] = &[&1i64, &"hello"];
            let _rows: Vec<Row> = client
                .query("SELECT $1::bigint, $2::text", params)
                .await?;
            let _one: Row = client
                .query_one("SELECT $1::bigint, $2::text", params)
                .await?;
            let _opt: Option<Row> = client
                .query_opt("SELECT $1::bigint, $2::text", params)
                .await?;
            let _count: u64 = client
                .execute("UPDATE items SET name = $2 WHERE id = $1", params)
                .await?;
            Ok(())
        }
        let _ = _check_signatures;
    }

    #[test]
    fn transaction_signatures_compile_with_mixed_params_and_consume_on_finish() {
        async fn _check_commit(client: &mut PgClient) -> Result<(), PgError> {
            let params: &[&(dyn ToSql + Sync)] = &[&1i64, &"hello"];
            let tx: PgTransaction<'_> = client.begin().await?;
            let _rows: Vec<Row> = tx.query("SELECT $1::bigint, $2::text", params).await?;
            let _one: Row = tx.query_one("SELECT $1::bigint, $2::text", params).await?;
            let _opt: Option<Row> = tx.query_opt("SELECT $1::bigint, $2::text", params).await?;
            let _count: u64 = tx
                .execute("UPDATE items SET name = $2 WHERE id = $1", params)
                .await?;
            tx.commit().await?;
            Ok(())
        }

        async fn _check_rollback(client: &mut PgClient) -> Result<(), PgError> {
            let tx: PgTransaction<'_> = client.begin().await?;
            let _count: u64 = tx.execute("DELETE FROM items WHERE id = $1", &[&1i64]).await?;
            tx.rollback().await?;
            Ok(())
        }

        let _ = _check_commit;
        let _ = _check_rollback;
    }

    #[test]
    fn c_abi_postgres_rejects_empty_dsn_and_parses_params() {
        unsafe {
            let mut err: *mut u8 = std::ptr::null_mut();
            let empty_dsn = ffi_stubs::gob_str_from_utf8_raw(b"".as_ptr(), 0);
            assert!(gob_pg_connect(empty_dsn, &mut err).is_null());
            assert!(!err.is_null());

            err = std::ptr::null_mut();
            let bad_dsn = ffi_stubs::gob_str_from_utf8_raw(b"not-a-dsn://[bad".as_ptr(), 16);
            assert!(gob_pg_connect(bad_dsn, &mut err).is_null());
            assert!(!err.is_null());

            // Null handle checks & idempotent close.
            err = std::ptr::null_mut();
            let sql = ffi_stubs::gob_str_from_utf8_raw(b"SELECT 1".as_ptr(), 8);
            let params = ffi_stubs::gob_vec_new(0, 0);
            assert_eq!(gob_pg_execute(std::ptr::null(), sql, params, &mut err), -1);
            assert!(!err.is_null());
            err = std::ptr::null_mut();
            assert_eq!(gob_pg_begin(std::ptr::null(), &mut err), -1);
            assert!(!err.is_null());
            err = std::ptr::null_mut();
            assert_eq!(gob_pg_commit(std::ptr::null(), &mut err), -1);
            assert!(!err.is_null());
            err = std::ptr::null_mut();
            assert_eq!(gob_pg_rollback(std::ptr::null(), &mut err), -1);
            assert!(!err.is_null());
            gob_pg_close(std::ptr::null_mut());
        }

        assert!(matches!(parse_pg_param("n").unwrap(), OwnedPgParam::Null));
        assert!(matches!(parse_pg_param("b1").unwrap(), OwnedPgParam::Bool(true)));
        assert!(matches!(parse_pg_param("i-42").unwrap(), OwnedPgParam::I64(-42)));
        assert!(matches!(parse_pg_param("shello").unwrap(), OwnedPgParam::Text(ref s) if s == "hello"));
        assert!(parse_pg_param("xbad").is_err());
    }

    #[test]
    fn cached_pg_classification_and_empty_dsn_rejected() {
        assert_eq!(classify_cached_pg(false, false), CachedPgAction::Reuse);
        assert_eq!(
            classify_cached_pg(false, true),
            CachedPgAction::RollbackThenReuse
        );
        assert_eq!(classify_cached_pg(true, false), CachedPgAction::Reconnect);
        assert_eq!(classify_cached_pg(true, true), CachedPgAction::Reconnect);

        unsafe {
            let mut err: *mut u8 = std::ptr::null_mut();
            let empty_dsn = ffi_stubs::gob_str_from_utf8_raw(b"   ".as_ptr(), 3);
            assert!(gob_pg_connect_cached(empty_dsn, &mut err).is_null());
            assert!(!err.is_null());

            err = std::ptr::null_mut();
            let bad_dsn = ffi_stubs::gob_str_from_utf8_raw(b"not-a-dsn://[bad".as_ptr(), 16);
            assert!(gob_pg_connect_cached(bad_dsn, &mut err).is_null());
            assert!(!err.is_null());
        }
    }
}
