use libsqlite3_sys as sql;
use std::ffi::CString;
use std::path::Path;
use std::ptr::{null, null_mut};

pub struct Store(*mut sql::sqlite3);

impl Store {
    pub fn open(path: &Path) -> Result<Self, String> {
        let path = CString::new(path.as_os_str().as_encoded_bytes()).map_err(|e| e.to_string())?;
        let mut db = null_mut();
        let flags = sql::SQLITE_OPEN_READWRITE | sql::SQLITE_OPEN_CREATE;
        if unsafe { sql::sqlite3_open_v2(path.as_ptr(), &mut db, flags, null()) } != sql::SQLITE_OK {
            unsafe { sql::sqlite3_close(db) };
            return Err("cannot open the database".into());
        }
        let store = Store(db);
        let setup = c"PRAGMA journal_mode=DELETE; PRAGMA cache_size=-16; CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value BLOB NOT NULL)";
        if unsafe { sql::sqlite3_exec(db, setup.as_ptr(), None, null_mut(), null_mut()) } != sql::SQLITE_OK {
            return Err("cannot prepare the database".into());
        }
        Ok(store)
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        let mut statement = null_mut();
        unsafe {
            if sql::sqlite3_prepare_v2(self.0, c"SELECT value FROM state WHERE key = ?1".as_ptr(), -1, &mut statement, null_mut()) != sql::SQLITE_OK {
                return None;
            }
            sql::sqlite3_bind_text(statement, 1, key.as_ptr().cast(), key.len() as i32, sql::SQLITE_STATIC());
            let value = (sql::sqlite3_step(statement) == sql::SQLITE_ROW).then(|| {
                let data = sql::sqlite3_column_blob(statement, 0).cast::<u8>();
                let len = sql::sqlite3_column_bytes(statement, 0) as usize;
                if len == 0 { Vec::new() } else { std::slice::from_raw_parts(data, len).to_vec() }
            });
            sql::sqlite3_finalize(statement);
            value
        }
    }

    pub fn put(&self, key: &str, value: &[u8]) -> Result<(), String> {
        let mut statement = null_mut();
        unsafe {
            if sql::sqlite3_prepare_v2(self.0, c"INSERT OR REPLACE INTO state VALUES (?1, ?2)".as_ptr(), -1, &mut statement, null_mut()) != sql::SQLITE_OK {
                return Err("cannot write to the database".into());
            }
            sql::sqlite3_bind_text(statement, 1, key.as_ptr().cast(), key.len() as i32, sql::SQLITE_STATIC());
            sql::sqlite3_bind_blob(statement, 2, value.as_ptr().cast(), value.len() as i32, sql::SQLITE_STATIC());
            let done = sql::sqlite3_step(statement) == sql::SQLITE_DONE;
            sql::sqlite3_finalize(statement);
            done.then_some(()).ok_or_else(|| "cannot write to the database".into())
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        unsafe { sql::sqlite3_close(self.0) };
    }
}
