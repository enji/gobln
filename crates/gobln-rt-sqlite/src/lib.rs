//! Minimal parameterized-query-only SQLite client wrapper built on `rusqlite` + `spawn_blocking`.
//!
//! Intended for local verification, E2E mocking, and in-memory testing.
//! No ORM, no compile-time database macros, and no SQL string-interpolation helpers.

use std::collections::HashMap;
use std::error::Error as StdError;
use std::fmt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::Connection;
pub use rusqlite::Row;
use rusqlite::params_from_iter;
pub use rusqlite::types::Value;

/// Error returned by [`SqliteClient`] operations.
#[derive(Debug)]
pub enum SqliteError {
    /// Invalid configuration or open path.
    Config(String),
    /// Error reported by SQLite / `rusqlite`.
    Query(rusqlite::Error),
    /// Failure joining a `spawn_blocking` task or acquiring a poisoned connection mutex.
    Task(String),
}

impl fmt::Display for SqliteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(msg) => write!(f, "sqlite config error: {msg}"),
            Self::Query(err) => write!(f, "sqlite query error: {err}"),
            Self::Task(msg) => write!(f, "sqlite task error: {msg}"),
        }
    }
}

impl StdError for SqliteError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Query(err) => Some(err),
            Self::Config(_) | Self::Task(_) => None,
        }
    }
}

impl From<rusqlite::Error> for SqliteError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Query(err)
    }
}

/// Minimal async SQLite client wrapping a synchronous `rusqlite::Connection` behind
/// `Arc<Mutex<Connection>>` and `tokio::task::spawn_blocking`.
#[derive(Clone)]
pub struct SqliteClient {
    conn: Arc<Mutex<Connection>>,
}

impl SqliteClient {
    /// Opens an isolated in-memory SQLite database.
    pub fn open_in_memory() -> Result<Self, SqliteError> {
        let conn = Connection::open_in_memory().map_err(SqliteError::Query)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Opens or creates a SQLite database file at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, SqliteError> {
        let p = path.as_ref();
        if p.as_os_str().is_empty() {
            return Err(SqliteError::Config("database path must not be empty".to_string()));
        }
        let conn = Connection::open(p).map_err(SqliteError::Query)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Executes a parameterized SQL statement and returns the number of affected rows.
    pub async fn execute(&self, sql: String, params: Vec<Value>) -> Result<usize, SqliteError> {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            guard
                .execute(&sql, params_from_iter(params))
                .map_err(SqliteError::Query)
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }

    /// Executes a parameterized SQL query and maps every returned row.
    pub async fn query_rows<T, F>(
        &self,
        sql: String,
        params: Vec<Value>,
        mut map: F,
    ) -> Result<Vec<T>, SqliteError>
    where
        T: Send + 'static,
        F: FnMut(&Row<'_>) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            let mut stmt = guard.prepare(&sql).map_err(SqliteError::Query)?;
            let mapped = stmt
                .query_map(params_from_iter(params), |row| map(row))
                .map_err(SqliteError::Query)?;
            let mut out = Vec::new();
            for item in mapped {
                out.push(item.map_err(SqliteError::Query)?);
            }
            Ok(out)
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }

    /// Executes a parameterized SQL query returning at most one mapped row.
    pub async fn query_opt<T, F>(
        &self,
        sql: String,
        params: Vec<Value>,
        map: F,
    ) -> Result<Option<T>, SqliteError>
    where
        T: Send + 'static,
        F: FnOnce(&Row<'_>) -> Result<T, rusqlite::Error> + Send + 'static,
    {
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || {
            let guard = conn
                .lock()
                .map_err(|_| SqliteError::Task("sqlite connection mutex poisoned".to_string()))?;
            let mut stmt = guard.prepare(&sql).map_err(SqliteError::Query)?;
            let mut rows = stmt
                .query(params_from_iter(params))
                .map_err(SqliteError::Query)?;
            match rows.next().map_err(SqliteError::Query)? {
                Some(row) => Ok(Some(map(row).map_err(SqliteError::Query)?)),
                None => Ok(None),
            }
        })
        .await
        .map_err(|e| SqliteError::Task(format!("spawn_blocking join error: {e}")))?
    }
}

// ===== Synchronous C ABI (`libgobln_rt_sqlite.a`) =====

/// RC-managed SQLite handle matching the indirect-drop layout (`RcKind::ManagedPtr = 6`):
/// `[rc: i64 (+0), _pad: i64 (+8), payload: *mut SqliteHandle (+16), drop_fn (+24)]`.
#[repr(C)]
struct GobSqlite {
    rc: i64,
    _pad: i64,
    payload: *mut SqliteHandle,
    drop_fn: extern "C" fn(*mut u8),
}

struct SqliteHandle {
    client: SqliteClient,
    rt: tokio::runtime::Runtime,
    cache_key: Option<String>,
    in_tx: AtomicBool,
}

fn sqlite_cache() -> &'static Mutex<HashMap<String, Vec<SqliteHandle>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Vec<SqliteHandle>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn normalize_sqlite_cache_key(path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == ":memory:" {
        return None;
    }
    if let Ok(canon) = std::fs::canonicalize(trimmed) {
        return Some(canon.to_string_lossy().into_owned());
    }
    Some(trimmed.to_string())
}

fn sqlite_best_effort_rollback(handle: &SqliteHandle) -> bool {
    handle
        .rt
        .block_on(handle.client.execute("ROLLBACK".to_string(), Vec::new()))
        .is_ok()
}

extern "C" fn gob_sqlite_drop_payload(raw: *mut u8) {
    if raw.is_null() {
        return;
    }
    let handle = unsafe { *Box::from_raw(raw as *mut SqliteHandle) };
    if let Some(ref key) = handle.cache_key {
        if handle.in_tx.swap(false, Ordering::SeqCst) {
            let _ = sqlite_best_effort_rollback(&handle);
        }
        if let Ok(mut map) = sqlite_cache().lock() {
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
        .map_err(|_| "invalid UTF-8 string passed to sqlite runtime".to_string())
}

fn parse_sql_param(encoded: &str) -> Result<Value, String> {
    if encoded.is_empty() || encoded == "n" {
        return Ok(Value::Null);
    }
    let mut chars = encoded.chars();
    let tag = chars.next().unwrap();
    let rest = &encoded[tag.len_utf8()..];
    match tag {
        's' => Ok(Value::Text(rest.to_string())),
        'i' => rest
            .parse::<i64>()
            .map(Value::Integer)
            .map_err(|_| format!("invalid integer sqlite param: `{rest}`")),
        'f' => rest
            .parse::<f64>()
            .map(Value::Real)
            .map_err(|_| format!("invalid float sqlite param: `{rest}`")),
        'b' => match rest {
            "1" | "true" => Ok(Value::Integer(1)),
            "0" | "false" => Ok(Value::Integer(0)),
            _ => Err(format!("invalid bool sqlite param: `{rest}`")),
        },
        _ => Err(format!(
            "invalid sqlite param tag in `{encoded}` (expected n, s<text>, i<i64>, f<f64>, b1/b0)"
        )),
    }
}

unsafe fn read_sql_params(params_vec: *const u8) -> Result<Vec<Value>, String> {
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
        out.push(parse_sql_param(s)?);
    }
    Ok(out)
}

fn wrap_sqlite_handle(handle: SqliteHandle) -> *mut u8 {
    let hdr = unsafe { gob_alloc(std::mem::size_of::<GobSqlite>()) as *mut GobSqlite };
    let payload = Box::into_raw(Box::new(handle));
    unsafe {
        (*hdr).rc = 1;
        (*hdr)._pad = 0;
        (*hdr).payload = payload;
        (*hdr).drop_fn = gob_sqlite_drop_payload;
    }
    hdr as *mut u8
}

fn box_sqlite(client: SqliteClient, cache_key: Option<String>, out_err: *mut *mut u8) -> *mut u8 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            write_err(out_err, &format!("sqlite runtime init failed: {e}"));
            return std::ptr::null_mut();
        }
    };
    if let Err(e) = rt.block_on(client.query_rows(
        "PRAGMA busy_timeout = 5000;".to_string(),
        Vec::new(),
        |_| Ok(()),
    )) {
        write_err(out_err, &e.to_string());
        return std::ptr::null_mut();
    }
    wrap_sqlite_handle(SqliteHandle {
        client,
        rt,
        cache_key,
        in_tx: AtomicBool::new(false),
    })
}

#[inline]
unsafe fn borrow_sqlite<'a>(ptr: *const u8, out_err: *mut *mut u8) -> Option<&'a SqliteHandle> {
    if ptr.is_null() {
        write_err(out_err, "null SQLite handle");
        return None;
    }
    let hdr = ptr as *const GobSqlite;
    let payload = unsafe { (*hdr).payload };
    if payload.is_null() {
        write_err(out_err, "SQLite handle is already closed");
        return None;
    }
    Some(unsafe { &*payload })
}

fn sqlite_cell_to_string(row: &Row<'_>, idx: usize) -> Result<String, rusqlite::Error> {
    match row.get_ref(idx)? {
        rusqlite::types::ValueRef::Null => Ok(String::new()),
        rusqlite::types::ValueRef::Integer(i) => Ok(i.to_string()),
        rusqlite::types::ValueRef::Real(f) => Ok(f.to_string()),
        rusqlite::types::ValueRef::Text(b) => Ok(String::from_utf8_lossy(b).into_owned()),
        rusqlite::types::ValueRef::Blob(b) => Ok(format!("<blob {} bytes>", b.len())),
    }
}

/// Opens an isolated in-memory SQLite database.
/// Returns non-null handle on success, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_open_in_memory(out_err: *mut *mut u8) -> *mut u8 {
    match SqliteClient::open_in_memory() {
        Ok(client) => box_sqlite(client, None, out_err),
        Err(e) => {
            write_err(out_err, &e.to_string());
            std::ptr::null_mut()
        }
    }
}

/// Opens or creates a SQLite database file at `path`.
/// Returns non-null handle on success, or null with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_open(path: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let p = match unsafe { read_gob_str(path) } {
        Ok(s) => s,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    match SqliteClient::open(p) {
        Ok(client) => box_sqlite(client, None, out_err),
        Err(e) => {
            write_err(out_err, &e.to_string());
            std::ptr::null_mut()
        }
    }
}

/// Opens or reuses a cached SQLite file handle keyed by normalized `path`.
/// Never caches `:memory:` or empty paths. Auto-rolls back leftover transactions on reuse/`close`.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_open_cached(path: *const u8, out_err: *mut *mut u8) -> *mut u8 {
    let p = match unsafe { read_gob_str(path) } {
        Ok(s) => s,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let Some(key) = normalize_sqlite_cache_key(p) else {
        return gob_sqlite_open(path, out_err);
    };
    if let Ok(mut map) = sqlite_cache().lock()
        && let Some(bucket) = map.get_mut(&key)
        && let Some(handle) = bucket.pop()
    {
        drop(map);
        if handle.in_tx.swap(false, Ordering::SeqCst) {
            let _ = sqlite_best_effort_rollback(&handle);
        }
        return wrap_sqlite_handle(handle);
    }
    match SqliteClient::open(p) {
        Ok(client) => {
            let cache_key = normalize_sqlite_cache_key(p).unwrap_or(key);
            box_sqlite(client, Some(cache_key), out_err)
        }
        Err(e) => {
            write_err(out_err, &e.to_string());
            std::ptr::null_mut()
        }
    }
}

/// Executes a parameterized SQL statement on `db`.
/// Returns affected row count (`>= 0`) on success, or `-1` with `*out_err` set on failure.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_execute(
    db: *const u8,
    sql: *const u8,
    params: *const u8,
    out_err: *mut *mut u8,
) -> i64 {
    let Some(handle) = (unsafe { borrow_sqlite(db, out_err) }) else {
        return -1;
    };
    let sql_str = match unsafe { read_gob_str(sql) } {
        Ok(s) => s.to_string(),
        Err(e) => {
            write_err(out_err, &e);
            return -1;
        }
    };
    let bound = match unsafe { read_sql_params(params) } {
        Ok(v) => v,
        Err(e) => {
            write_err(out_err, &e);
            return -1;
        }
    };
    match handle.rt.block_on(handle.client.execute(sql_str, bound)) {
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
pub extern "C" fn gob_sqlite_query(
    db: *const u8,
    sql: *const u8,
    params: *const u8,
    out_err: *mut *mut u8,
) -> *mut u8 {
    let Some(handle) = (unsafe { borrow_sqlite(db, out_err) }) else {
        return std::ptr::null_mut();
    };
    let sql_str = match unsafe { read_gob_str(sql) } {
        Ok(s) => s.to_string(),
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let bound = match unsafe { read_sql_params(params) } {
        Ok(v) => v,
        Err(e) => {
            write_err(out_err, &e);
            return std::ptr::null_mut();
        }
    };
    let rows = match handle.rt.block_on(handle.client.query_rows(sql_str, bound, |row| {
        let ncols = row.as_ref().column_count();
        let mut cells = Vec::with_capacity(ncols);
        for c in 0..ncols {
            cells.push(sqlite_cell_to_string(row, c)?);
        }
        Ok(cells)
    })) {
        Ok(r) => r,
        Err(e) => {
            write_err(out_err, &e.to_string());
            return std::ptr::null_mut();
        }
    };

    let mut outer = unsafe { gob_vec_new(8 | RC_TAG_VEC, rows.len() as i64) };
    if outer.is_null() {
        trap("gobln runtime trap: sqlite query vector allocation failed\n");
    }
    for row in rows {
        let mut inner = unsafe { gob_vec_new(8 | RC_TAG_STRING, row.len() as i64) };
        for cell in row {
            let s = unsafe { gob_str_from_utf8_raw(cell.as_ptr(), cell.len()) };
            inner = unsafe { gob_vec_push64(inner, s as usize as i64) };
        }
        outer = unsafe { gob_vec_push64(outer, inner as usize as i64) };
    }
    outer
}

fn sqlite_tx_stmt(db: *const u8, stmt: &str, out_err: *mut *mut u8) -> i64 {
    let Some(handle) = (unsafe { borrow_sqlite(db, out_err) }) else {
        return -1;
    };
    match handle
        .rt
        .block_on(handle.client.execute(stmt.to_string(), Vec::new()))
    {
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

/// Begins a SQLite transaction (`BEGIN`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_begin(db: *const u8, out_err: *mut *mut u8) -> i64 {
    sqlite_tx_stmt(db, "BEGIN", out_err)
}

/// Commits the active SQLite transaction (`COMMIT`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_commit(db: *const u8, out_err: *mut *mut u8) -> i64 {
    sqlite_tx_stmt(db, "COMMIT", out_err)
}

/// Rolls back the active SQLite transaction (`ROLLBACK`). Returns `0` on success, `-1` with `*out_err` on error.
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_rollback(db: *const u8, out_err: *mut *mut u8) -> i64 {
    sqlite_tx_stmt(db, "ROLLBACK", out_err)
}

/// Closes a SQLite handle early (idempotent; safe if RC drop runs afterwards).
#[unsafe(no_mangle)]
pub extern "C" fn gob_sqlite_close(db: *mut u8) {
    if db.is_null() {
        return;
    }
    unsafe {
        let hdr = db as *mut GobSqlite;
        let payload = (*hdr).payload;
        if !payload.is_null() {
            (*hdr).payload = std::ptr::null_mut();
            gob_sqlite_drop_payload(payload as *mut u8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_std_error<E: StdError>(_: &E) {}

    #[test]
    fn sqlite_error_display_and_std_error_impl() {
        let cfg = SqliteError::Config("database path must not be empty".to_string());
        assert_std_error(&cfg);
        assert_eq!(cfg.to_string(), "sqlite config error: database path must not be empty");
        assert!(cfg.source().is_none());

        let task = SqliteError::Task("mutex poisoned".to_string());
        assert_std_error(&task);
        assert_eq!(task.to_string(), "sqlite task error: mutex poisoned");
        assert!(task.source().is_none());

        let empty_path = SqliteClient::open("");
        assert!(matches!(empty_path, Err(SqliteError::Config(_))));
    }

    #[tokio::test]
    async fn in_memory_crud_round_trip() {
        let db = SqliteClient::open_in_memory().expect("open in memory");
        db.execute(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL, done INTEGER NOT NULL)"
                .to_string(),
            vec![],
        )
        .await
        .expect("create table");

        // INSERT
        let inserted = db
            .execute(
                "INSERT INTO items (id, name, done) VALUES (?1, ?2, ?3)".to_string(),
                vec![
                    Value::Integer(1),
                    Value::Text("first".to_string()),
                    Value::Integer(0),
                ],
            )
            .await
            .expect("insert");
        assert_eq!(inserted, 1);

        // SELECT
        let rows = db
            .query_rows(
                "SELECT id, name, done FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )
            .await
            .expect("select");
        assert_eq!(rows, vec![(1, "first".to_string(), 0)]);

        // UPDATE
        let updated = db
            .execute(
                "UPDATE items SET name = ?1, done = ?2 WHERE id = ?3".to_string(),
                vec![
                    Value::Text("updated".to_string()),
                    Value::Integer(1),
                    Value::Integer(1),
                ],
            )
            .await
            .expect("update");
        assert_eq!(updated, 1);

        let found = db
            .query_opt(
                "SELECT name FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| r.get::<_, String>(0),
            )
            .await
            .expect("query_opt hit");
        assert_eq!(found, Some("updated".to_string()));

        // DELETE
        let deleted = db
            .execute(
                "DELETE FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
            )
            .await
            .expect("delete");
        assert_eq!(deleted, 1);

        let missing = db
            .query_opt(
                "SELECT name FROM items WHERE id = ?1".to_string(),
                vec![Value::Integer(1)],
                |r| r.get::<_, String>(0),
            )
            .await
            .expect("query_opt miss");
        assert_eq!(missing, None);
    }

    #[tokio::test]
    async fn malformed_sql_and_constraint_violation_return_query_error() {
        let db = SqliteClient::open_in_memory().expect("open in memory");
        let bad = db.execute("NOT VALID SQL".to_string(), vec![]).await;
        assert!(matches!(bad, Err(SqliteError::Query(_))));

        db.execute(
            "CREATE TABLE uniq (id INTEGER PRIMARY KEY, code TEXT NOT NULL UNIQUE)".to_string(),
            vec![],
        )
        .await
        .expect("create uniq");
        db.execute(
            "INSERT INTO uniq (id, code) VALUES (?1, ?2)".to_string(),
            vec![Value::Integer(1), Value::Text("dup".to_string())],
        )
        .await
        .expect("insert first");

        let dup = db
            .execute(
                "INSERT INTO uniq (id, code) VALUES (?1, ?2)".to_string(),
                vec![Value::Integer(2), Value::Text("dup".to_string())],
            )
            .await;
        assert!(matches!(dup, Err(SqliteError::Query(_))));
    }

    #[test]
    fn c_abi_sqlite_crud_and_idempotent_close() {
        unsafe {
            let mut err: *mut u8 = std::ptr::null_mut();
            let db = gob_sqlite_open_in_memory(&mut err);
            assert!(!db.is_null());
            assert!(err.is_null());

            let create_bytes = b"CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT NOT NULL, done INTEGER NOT NULL)";
            let create_sql = ffi_stubs::gob_str_from_utf8_raw(create_bytes.as_ptr(), create_bytes.len());
            let empty_params = ffi_stubs::gob_vec_new(0, 0);
            assert_eq!(gob_sqlite_execute(db, create_sql, empty_params, &mut err), 0);

            let ins_bytes = b"INSERT INTO items (id, title, done) VALUES (?1, ?2, ?3)";
            let ins_sql = ffi_stubs::gob_str_from_utf8_raw(ins_bytes.as_ptr(), ins_bytes.len());
            let mut ins_params = ffi_stubs::gob_vec_new(0, 3);
            for p in ["i7", "shello sqlite", "b1"] {
                let s = ffi_stubs::gob_str_from_utf8_raw(p.as_ptr(), p.len());
                ins_params = ffi_stubs::gob_vec_push64(ins_params, s as usize as i64);
            }
            assert_eq!(gob_sqlite_execute(db, ins_sql, ins_params, &mut err), 1);

            let sel_bytes = b"SELECT id, title, done FROM items WHERE id = ?1";
            let sel_sql = ffi_stubs::gob_str_from_utf8_raw(sel_bytes.as_ptr(), sel_bytes.len());
            let mut sel_params = ffi_stubs::gob_vec_new(0, 1);
            let p7 = ffi_stubs::gob_str_from_utf8_raw(b"i7".as_ptr(), 2);
            sel_params = ffi_stubs::gob_vec_push64(sel_params, p7 as usize as i64);
            let rows = gob_sqlite_query(db, sel_sql, sel_params, &mut err);
            assert!(!rows.is_null());
            assert_eq!(ffi_stubs::gob_vec_len(rows), 1);
            let row0 = ffi_stubs::gob_vec_get_raw(rows, 0) as usize as *const u8;
            assert_eq!(ffi_stubs::gob_vec_len(row0), 3);
            let read = |i: i64| {
                let p = ffi_stubs::gob_vec_get_raw(row0, i) as usize as *const u8;
                let mut l = 0usize;
                let d = ffi_stubs::gob_str_raw_data(p, &mut l);
                std::str::from_utf8(std::slice::from_raw_parts(d, l))
                    .unwrap()
                    .to_string()
            };
            assert_eq!(read(0), "7");
            assert_eq!(read(1), "hello sqlite");
            assert_eq!(read(2), "1");

            // Invalid param tag returns error cleanly.
            let mut bad_params = ffi_stubs::gob_vec_new(0, 1);
            let bad = ffi_stubs::gob_str_from_utf8_raw(b"x123".as_ptr(), 4);
            bad_params = ffi_stubs::gob_vec_push64(bad_params, bad as usize as i64);
            assert_eq!(gob_sqlite_execute(db, sel_sql, bad_params, &mut err), -1);
            assert!(!err.is_null());

            // Close is idempotent; subsequent calls report closed handle cleanly.
            err = std::ptr::null_mut();
            gob_sqlite_close(db);
            gob_sqlite_close(db);
            assert_eq!(gob_sqlite_execute(db, create_sql, empty_params, &mut err), -1);
            assert!(!err.is_null());
        }
    }

    #[test]
    fn c_abi_sqlite_transactions_commit_rollback_and_errors() {
        unsafe {
            let mut err: *mut u8 = std::ptr::null_mut();
            let db = gob_sqlite_open_in_memory(&mut err);
            assert!(!db.is_null());
            let empty_params = ffi_stubs::gob_vec_new(0, 0);

            let create_bytes = b"CREATE TABLE tx_items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)";
            let create_sql = ffi_stubs::gob_str_from_utf8_raw(create_bytes.as_ptr(), create_bytes.len());
            assert_eq!(gob_sqlite_execute(db, create_sql, empty_params, &mut err), 0);

            let ins_bytes = b"INSERT INTO tx_items (id, name) VALUES (?1, ?2)";
            let ins_sql = ffi_stubs::gob_str_from_utf8_raw(ins_bytes.as_ptr(), ins_bytes.len());
            let sel_bytes = b"SELECT id, name FROM tx_items ORDER BY id ASC";
            let sel_sql = ffi_stubs::gob_str_from_utf8_raw(sel_bytes.as_ptr(), sel_bytes.len());

            // 1. commit/rollback without active transaction fail cleanly.
            err = std::ptr::null_mut();
            assert_eq!(gob_sqlite_commit(db, &mut err), -1);
            assert!(!err.is_null());
            err = std::ptr::null_mut();
            assert_eq!(gob_sqlite_rollback(db, &mut err), -1);
            assert!(!err.is_null());

            // 2. begin -> INSERT -> rollback leaves 0 rows.
            err = std::ptr::null_mut();
            assert_eq!(gob_sqlite_begin(db, &mut err), 0);
            let mut p1 = ffi_stubs::gob_vec_new(0, 2);
            for raw in ["i1", "srolled_back"] {
                let s = ffi_stubs::gob_str_from_utf8_raw(raw.as_ptr(), raw.len());
                p1 = ffi_stubs::gob_vec_push64(p1, s as usize as i64);
            }
            assert_eq!(gob_sqlite_execute(db, ins_sql, p1, &mut err), 1);
            assert_eq!(gob_sqlite_rollback(db, &mut err), 0);
            let rows_after_rb = gob_sqlite_query(db, sel_sql, empty_params, &mut err);
            assert_eq!(ffi_stubs::gob_vec_len(rows_after_rb), 0);

            // 3. begin -> INSERT -> commit persists 1 row.
            assert_eq!(gob_sqlite_begin(db, &mut err), 0);
            let mut p2 = ffi_stubs::gob_vec_new(0, 2);
            for raw in ["i2", "scommitted"] {
                let s = ffi_stubs::gob_str_from_utf8_raw(raw.as_ptr(), raw.len());
                p2 = ffi_stubs::gob_vec_push64(p2, s as usize as i64);
            }
            assert_eq!(gob_sqlite_execute(db, ins_sql, p2, &mut err), 1);
            assert_eq!(gob_sqlite_commit(db, &mut err), 0);
            let rows_after_commit = gob_sqlite_query(db, sel_sql, empty_params, &mut err);
            assert_eq!(ffi_stubs::gob_vec_len(rows_after_commit), 1);

            gob_sqlite_close(db);
            err = std::ptr::null_mut();
            assert_eq!(gob_sqlite_begin(db, &mut err), -1);
            assert!(!err.is_null());
        }
    }

    #[test]
    fn c_abi_sqlite_open_cached_reuses_rolls_back_and_sets_busy_timeout() {
        unsafe {
            let unique = format!(
                "gobln_sqlite_cache_test_{}_{}.db",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            let db_path = std::env::temp_dir().join(unique);
            let path_str = db_path.to_string_lossy().into_owned();
            let p_gob = ffi_stubs::gob_str_from_utf8_raw(path_str.as_ptr(), path_str.len());
            let empty_params = ffi_stubs::gob_vec_new(0, 0);
            let mut err: *mut u8 = std::ptr::null_mut();

            // 1. Open cached handle, verify busy_timeout == 5000, create table.
            let db1 = gob_sqlite_open_cached(p_gob, &mut err);
            assert!(!db1.is_null());
            let pragma_sql = ffi_stubs::gob_str_from_utf8_raw(
                b"PRAGMA busy_timeout;".as_ptr(),
                b"PRAGMA busy_timeout;".len(),
            );
            let pragma_rows = gob_sqlite_query(db1, pragma_sql, empty_params, &mut err);
            let row0 = ffi_stubs::gob_vec_get_raw(pragma_rows, 0) as usize as *const u8;
            let cell0 = ffi_stubs::gob_vec_get_raw(row0, 0) as usize as *const u8;
            let mut l = 0usize;
            let d = ffi_stubs::gob_str_raw_data(cell0, &mut l);
            assert_eq!(
                std::str::from_utf8(std::slice::from_raw_parts(d, l)).unwrap(),
                "5000"
            );

            let create_bytes = b"CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL)";
            let create_sql = ffi_stubs::gob_str_from_utf8_raw(create_bytes.as_ptr(), create_bytes.len());
            assert_eq!(gob_sqlite_execute(db1, create_sql, empty_params, &mut err), 0);

            // Capture underlying Arc<Mutex<Connection>> pointer to verify reuse.
            let ptr1 = Arc::as_ptr(&(*(*(db1 as *const GobSqlite)).payload).client.conn);

            // 2. Leave uncommitted INSERT open across close -> must auto-rollback!
            let ins_bytes = b"INSERT INTO items (id, name) VALUES (?1, ?2)";
            let ins_sql = ffi_stubs::gob_str_from_utf8_raw(ins_bytes.as_ptr(), ins_bytes.len());
            assert_eq!(gob_sqlite_begin(db1, &mut err), 0);
            let mut p1 = ffi_stubs::gob_vec_new(0, 2);
            for raw in ["i1", "suncommitted"] {
                let s = ffi_stubs::gob_str_from_utf8_raw(raw.as_ptr(), raw.len());
                p1 = ffi_stubs::gob_vec_push64(p1, s as usize as i64);
            }
            assert_eq!(gob_sqlite_execute(db1, ins_sql, p1, &mut err), 1);
            gob_sqlite_close(db1);

            // 3. Re-open cached -> same underlying Connection pointer, 0 uncommitted rows.
            let db2 = gob_sqlite_open_cached(p_gob, &mut err);
            assert!(!db2.is_null());
            let ptr2 = Arc::as_ptr(&(*(*(db2 as *const GobSqlite)).payload).client.conn);
            assert_eq!(ptr1, ptr2, "open_cached must reuse the underlying connection");

            let sel_bytes = b"SELECT id FROM items";
            let sel_sql = ffi_stubs::gob_str_from_utf8_raw(sel_bytes.as_ptr(), sel_bytes.len());
            let rows = gob_sqlite_query(db2, sel_sql, empty_params, &mut err);
            assert_eq!(ffi_stubs::gob_vec_len(rows), 0);

            // 4. Clean up cache entry & temp file.
            let key = normalize_sqlite_cache_key(&path_str).unwrap();
            gob_sqlite_close(db2);
            if let Ok(mut map) = sqlite_cache().lock() {
                map.remove(&key);
            }
            let _ = std::fs::remove_file(&db_path);
        }
    }
}
