use crate::signal_store::Database;
use libsqlite3_sys as sql;
use std::ptr::null_mut;

pub struct Store(Database);

impl Store {
    pub fn open(database: &Database) -> Result<Self, String> {
        let done = database.with_raw(|db| unsafe {
            sql::sqlite3_exec(db, c"CREATE TABLE IF NOT EXISTS state (key TEXT PRIMARY KEY, value BLOB NOT NULL)".as_ptr(), None, null_mut(), null_mut())
        });
        (done == sql::SQLITE_OK).then(|| Store(database.clone())).ok_or_else(|| "cannot prepare the database".into())
    }

    pub fn get(&self, key: &str) -> Option<Vec<u8>> {
        self.0.with_raw(|db| unsafe {
            let mut statement = null_mut();
            if sql::sqlite3_prepare_v2(db, c"SELECT value FROM state WHERE key = ?1".as_ptr(), -1, &mut statement, null_mut()) != sql::SQLITE_OK {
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
        })
    }

    pub fn put(&self, key: &str, value: &[u8]) -> Result<(), String> {
        self.0.with_raw(|db| unsafe {
            let mut statement = null_mut();
            if sql::sqlite3_prepare_v2(db, c"INSERT OR REPLACE INTO state VALUES (?1, ?2)".as_ptr(), -1, &mut statement, null_mut()) != sql::SQLITE_OK {
                return Err("cannot write to the database".into());
            }
            sql::sqlite3_bind_text(statement, 1, key.as_ptr().cast(), key.len() as i32, sql::SQLITE_STATIC());
            sql::sqlite3_bind_blob(statement, 2, value.as_ptr().cast(), value.len() as i32, sql::SQLITE_STATIC());
            let done = sql::sqlite3_step(statement) == sql::SQLITE_DONE;
            sql::sqlite3_finalize(statement);
            done.then_some(()).ok_or_else(|| "cannot write to the database".into())
        })
    }

    pub fn forget_signal(&self) -> Result<(), String> {
        let done = self.0.with_raw(|db| unsafe {
            sql::sqlite3_exec(db, c"DELETE FROM sessions; DELETE FROM identities; DELETE FROM prekeys; DELETE FROM signed_prekeys; DELETE FROM sender_keys; DELETE FROM lid_pn; DELETE FROM messages; DELETE FROM retries; DELETE FROM peer_data; DELETE FROM names; DELETE FROM media; DELETE FROM stories; DELETE FROM call_log".as_ptr(), None, null_mut(), null_mut())
        });
        (done == sql::SQLITE_OK).then_some(()).ok_or_else(|| String::from("cannot clear the old keys"))?;
        crate::appstate::forget(&self.0).map_err(|error| error.to_string())?;
        crate::send::forget(&self.0).map_err(|error| error.to_string())
    }
}
