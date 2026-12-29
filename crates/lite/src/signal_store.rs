use std::ffi::{c_int, c_void, CStr, CString};
use std::future::Future;
use std::marker::PhantomData;
use std::path::Path;
use std::pin::pin;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::thread::{self, ThreadId};

use async_trait::async_trait;
use libsqlite3_sys as ffi;
use rand::{CryptoRng, Rng};
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::{
    message_decrypt, CiphertextMessage, DecryptionResult, Direction, GenericSignedPreKey,
    IdentityChange, IdentityKey, IdentityKeyPair, IdentityKeyStore, PreKeyId, PreKeyRecord,
    PreKeyStore, ProtocolAddress, PublicKey, SenderKeyName, SenderKeyRecord, SenderKeyStore,
    SessionRecord, SessionStore, SignalProtocolError, SignedPreKeyId, SignedPreKeyRecord,
    SignedPreKeyStore, UsePQRatchet,
};
use wacore::store::Device;

const SCHEMA: &CStr = c"
CREATE TABLE IF NOT EXISTS sessions(address TEXT PRIMARY KEY NOT NULL, record BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS identities(address TEXT PRIMARY KEY NOT NULL, key BLOB NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS prekeys(id INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, record BLOB NOT NULL, uploaded INTEGER NOT NULL DEFAULT 0);
CREATE TABLE IF NOT EXISTS signed_prekeys(id INTEGER PRIMARY KEY NOT NULL, record BLOB NOT NULL);
CREATE TABLE IF NOT EXISTS sender_keys(name TEXT PRIMARY KEY NOT NULL, record BLOB NOT NULL) WITHOUT ROWID;
";

#[derive(Debug)]
pub struct SqliteError {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for SqliteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sqlite {}: {}", self.code, self.message)
    }
}

impl std::error::Error for SqliteError {}

pub(crate) fn state_error(message: &str) -> SignalProtocolError {
    SignalProtocolError::InvalidState("signal_store", message.into())
}

pub(crate) struct Connection {
    pub(crate) raw: *mut ffi::sqlite3,
    owner: Option<ThreadId>,
}

unsafe impl Send for Connection {}

impl Drop for Connection {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3_close(self.raw) };
    }
}

impl Connection {
    fn error(&self) -> SignalProtocolError {
        let (code, message) = unsafe {
            (
                ffi::sqlite3_extended_errcode(self.raw),
                CStr::from_ptr(ffi::sqlite3_errmsg(self.raw))
                    .to_string_lossy()
                    .into_owned(),
            )
        };
        SignalProtocolError::BackendError("sqlite", Box::new(SqliteError { code, message }))
    }

    pub(crate) fn execute(&self, sql: &CStr) -> Result<()> {
        crate::idle::release_code();
        let code = unsafe {
            ffi::sqlite3_exec(
                self.raw,
                sql.as_ptr(),
                None,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if code == ffi::SQLITE_OK {
            Ok(())
        } else {
            Err(self.error())
        }
    }

    pub(crate) fn prepare(&self, sql: &CStr) -> Result<Statement<'_>> {
        crate::idle::release_code();
        let mut raw = ptr::null_mut();
        let code = unsafe {
            ffi::sqlite3_prepare_v2(self.raw, sql.as_ptr(), -1, &mut raw, ptr::null_mut())
        };
        if code != ffi::SQLITE_OK {
            return Err(self.error());
        }
        Ok(Statement {
            raw,
            connection: self,
            bound: PhantomData,
        })
    }

    fn configure(&self) -> Result<()> {
        unsafe { ffi::sqlite3_busy_timeout(self.raw, 5000) };
        self.execute(c"PRAGMA cache_size=-16; PRAGMA temp_store=MEMORY; PRAGMA synchronous=FULL;")?;
        let mut journal = self.prepare(c"PRAGMA journal_mode=TRUNCATE")?;
        if !journal.step()? || journal.blob() != b"truncate" {
            return Err(state_error("journal_mode=TRUNCATE refused"));
        }
        drop(journal);
        let mut synchronous = self.prepare(c"PRAGMA synchronous")?;
        if !synchronous.step()? || synchronous.integer() != 2 {
            return Err(state_error("synchronous=FULL refused"));
        }
        drop(synchronous);
        self.execute(SCHEMA)
    }
}

pub(crate) struct Statement<'a> {
    raw: *mut ffi::sqlite3_stmt,
    connection: &'a Connection,
    bound: PhantomData<&'a [u8]>,
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        unsafe { ffi::sqlite3_finalize(self.raw) };
    }
}

impl<'a> Statement<'a> {
    fn check(&self, code: c_int) -> Result<()> {
        if code == ffi::SQLITE_OK {
            Ok(())
        } else {
            Err(self.connection.error())
        }
    }

    fn length(&self, length: usize) -> Result<c_int> {
        c_int::try_from(length).map_err(|_| state_error("value too large"))
    }

    pub(crate) fn bind_text(&mut self, index: c_int, value: &'a str) -> Result<()> {
        let length = self.length(value.len())?;
        self.check(unsafe {
            ffi::sqlite3_bind_text(self.raw, index, value.as_ptr().cast(), length, None)
        })
    }

    pub(crate) fn bind_blob(&mut self, index: c_int, value: &'a [u8]) -> Result<()> {
        let length = self.length(value.len())?;
        self.check(unsafe {
            ffi::sqlite3_bind_blob(self.raw, index, value.as_ptr().cast(), length, None)
        })
    }

    pub(crate) fn bind_id(&mut self, index: c_int, value: u32) -> Result<()> {
        self.check(unsafe { ffi::sqlite3_bind_int64(self.raw, index, value.into()) })
    }

    pub(crate) fn step(&mut self) -> Result<bool> {
        crate::idle::release_code();
        match unsafe { ffi::sqlite3_step(self.raw) } {
            ffi::SQLITE_ROW => Ok(true),
            ffi::SQLITE_DONE => Ok(false),
            _ => Err(self.connection.error()),
        }
    }

    pub(crate) fn blob(&self) -> &[u8] {
        unsafe {
            let data: *const c_void = ffi::sqlite3_column_blob(self.raw, 0);
            let length = ffi::sqlite3_column_bytes(self.raw, 0);
            if data.is_null() || length <= 0 {
                &[]
            } else {
                std::slice::from_raw_parts(data.cast(), length as usize)
            }
        }
    }

    pub(crate) fn integer(&self) -> i64 {
        unsafe { ffi::sqlite3_column_int64(self.raw, 0) }
    }
}

struct Shared {
    connection: Mutex<Connection>,
    released: Condvar,
}

#[derive(Clone)]
pub struct Database(Arc<Shared>);

#[derive(Clone)]
pub struct SignalStore {
    database: Database,
    local: Arc<(IdentityKeyPair, u32)>,
}

struct Transaction<'a> {
    database: &'a Database,
    open: bool,
}

impl Transaction<'_> {
    fn commit(mut self) -> Result<()> {
        self.database.lock().execute(c"COMMIT")?;
        self.open = false;
        Ok(())
    }
}

impl Drop for Transaction<'_> {
    fn drop(&mut self) {
        let mut connection = self.database.lock();
        if self.open {
            let _ = connection.execute(c"ROLLBACK");
        }
        connection.owner = None;
        drop(connection);
        self.database.0.released.notify_all();
    }
}

pub fn poll_ready<F: Future>(future: F) -> Result<F::Output> {
    let mut future = pin!(future);
    match future
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
    {
        Poll::Ready(value) => Ok(value),
        Poll::Pending => Err(state_error("future was not ready on first poll")),
    }
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let path = CString::new(path.as_os_str().as_encoded_bytes())
            .map_err(|_| state_error("path contains NUL"))?;
        let mut raw = ptr::null_mut();
        let code = unsafe {
            ffi::sqlite3_open_v2(
                path.as_ptr(),
                &mut raw,
                ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE | ffi::SQLITE_OPEN_NOMUTEX,
                ptr::null(),
            )
        };
        if raw.is_null() {
            return Err(state_error("sqlite allocation failed"));
        }
        let connection = Connection { raw, owner: None };
        if code != ffi::SQLITE_OK {
            return Err(connection.error());
        }
        connection.configure()?;
        Ok(Self(Arc::new(Shared {
            connection: Mutex::new(connection),
            released: Condvar::new(),
        })))
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, Connection> {
        let current = thread::current().id();
        let guard = self
            .0
            .connection
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.0
            .released
            .wait_while(guard, |connection| {
                connection.owner.is_some_and(|owner| owner != current)
            })
            .unwrap_or_else(|error| error.into_inner())
    }

    pub fn with_raw<T>(&self, operation: impl FnOnce(*mut ffi::sqlite3) -> T) -> T {
        operation(self.lock().raw)
    }

    pub fn transaction<T, E: From<SignalProtocolError>>(
        &self,
        operation: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let mut connection = self.lock();
        if connection.owner.is_some() {
            return Err(state_error("nested transaction").into());
        }
        connection.execute(c"BEGIN IMMEDIATE")?;
        connection.owner = Some(thread::current().id());
        drop(connection);
        let transaction = Transaction {
            database: self,
            open: true,
        };
        let value = operation()?;
        crate::idle::release_code();
        transaction.commit()?;
        Ok(value)
    }
}

impl SignalStore {
    pub fn new(database: &Database, identity: IdentityKeyPair, registration_id: u32) -> Self {
        Self {
            database: database.clone(),
            local: Arc::new((identity, registration_id)),
        }
    }

    pub fn for_device(database: &Database, device: &Device) -> Self {
        let identity = IdentityKeyPair::new(
            IdentityKey::new(device.identity_key.public_key),
            device.identity_key.private_key.clone(),
        );
        Self::new(database, identity, device.registration_id)
    }

    pub fn database(&self) -> &Database {
        &self.database
    }

    pub fn receive<T, R, E>(
        &self,
        address: &ProtocolAddress,
        ciphertext: &CiphertextMessage,
        rng: &mut R,
        persist: impl FnOnce(DecryptionResult) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        R: Rng + CryptoRng,
        E: From<SignalProtocolError>,
    {
        self.database.transaction(|| {
            let (mut sessions, mut identities, mut prekeys) =
                (self.clone(), self.clone(), self.clone());
            crate::idle::release_code();
            let result = poll_ready(message_decrypt(
                ciphertext,
                address,
                &mut sessions,
                &mut identities,
                &mut prekeys,
                self,
                rng,
                UsePQRatchet::No,
            ))??;
            crate::idle::release_code();
            if let Some(id) = result.consumed_prekey_id {
                self.delete_prekey(id.into())?;
            }
            crate::idle::release_code();
            persist(result)
        })
    }

    fn read<T>(
        &self,
        sql: &CStr,
        key: &str,
        decode: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_text(1, key)?;
        if statement.step()? {
            decode(statement.blob()).map(Some)
        } else {
            Ok(None)
        }
    }

    fn write(&self, sql: &CStr, key: &str, value: &[u8]) -> Result<()> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_text(1, key)?;
        statement.bind_blob(2, value)?;
        statement.step().map(|_| ())
    }

    fn read_id<T>(
        &self,
        sql: &CStr,
        id: u32,
        decode: impl FnOnce(&[u8]) -> Result<T>,
    ) -> Result<Option<T>> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_id(1, id)?;
        if statement.step()? {
            decode(statement.blob()).map(Some)
        } else {
            Ok(None)
        }
    }

    fn write_id(&self, sql: &CStr, id: u32, value: &[u8]) -> Result<()> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(sql)?;
        statement.bind_id(1, id)?;
        statement.bind_blob(2, value)?;
        statement.step().map(|_| ())
    }

    fn delete_prekey(&self, id: u32) -> Result<()> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(c"DELETE FROM prekeys WHERE id=?1")?;
        statement.bind_id(1, id)?;
        statement.step().map(|_| ())
    }
}

fn decode_identity(bytes: &[u8]) -> Result<IdentityKey> {
    Ok(IdentityKey::new(PublicKey::from_djb_public_key_bytes(
        bytes,
    )?))
}

#[async_trait]
impl SessionStore for SignalStore {
    async fn load_session(&self, address: &ProtocolAddress) -> Result<Option<SessionRecord>> {
        crate::idle::release_code();
        self.read(
            c"SELECT record FROM sessions WHERE address=?1",
            address.as_str(),
            |bytes| {
                let mut record = SessionRecord::deserialize(bytes)?;
                crate::idle::release_code();
        record.waive_counter_lease();
                Ok(record)
            },
        )
    }

    async fn has_session(&self, address: &ProtocolAddress) -> Result<bool> {
        self.read(
            c"SELECT 1 FROM sessions WHERE address=?1",
            address.as_str(),
            |_| Ok(()),
        )
        .map(|row| row.is_some())
    }

    async fn store_session(
        &mut self,
        address: &ProtocolAddress,
        mut record: SessionRecord,
    ) -> Result<()> {
        crate::idle::release_code();
        record.waive_counter_lease();
        self.write(
            c"INSERT INTO sessions(address,record) VALUES(?1,?2) ON CONFLICT(address) DO UPDATE SET record=excluded.record",
            address.as_str(),
            &record.serialize()?,
        )
    }
}

#[async_trait]
impl IdentityKeyStore for SignalStore {
    async fn get_identity_key_pair(&self) -> Result<IdentityKeyPair> {
        Ok(self.local.0.clone())
    }

    async fn get_local_registration_id(&self) -> Result<u32> {
        Ok(self.local.1)
    }

    async fn save_identity(
        &mut self,
        address: &ProtocolAddress,
        identity: &IdentityKey,
    ) -> Result<IdentityChange> {
        let previous = self.get_identity(address).await?;
        if previous.as_ref() == Some(identity) {
            return Ok(IdentityChange::NewOrUnchanged);
        }
        self.write(
            c"INSERT INTO identities(address,key) VALUES(?1,?2) ON CONFLICT(address) DO UPDATE SET key=excluded.key",
            address.as_str(),
            identity.public_key().public_key_bytes(),
        )?;
        Ok(IdentityChange::from_changed(previous.is_some()))
    }

    async fn is_trusted_identity(
        &self,
        _address: &ProtocolAddress,
        _identity: &IdentityKey,
        _direction: Direction,
    ) -> Result<bool> {
        Ok(true)
    }

    async fn get_identity(&self, address: &ProtocolAddress) -> Result<Option<IdentityKey>> {
        self.read(
            c"SELECT key FROM identities WHERE address=?1",
            address.as_str(),
            decode_identity,
        )
    }
}

#[async_trait]
impl PreKeyStore for SignalStore {
    async fn get_pre_key(&self, id: PreKeyId) -> Result<PreKeyRecord> {
        self.read_id(
            c"SELECT record FROM prekeys WHERE id=?1",
            id.into(),
            PreKeyRecord::deserialize,
        )?
        .ok_or(SignalProtocolError::InvalidPreKeyId)
    }

    async fn save_pre_key(&mut self, id: PreKeyId, record: &PreKeyRecord) -> Result<()> {
        self.write_id(
            c"INSERT INTO prekeys(id,record) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET record=excluded.record",
            id.into(),
            &record.serialize()?,
        )
    }

    async fn remove_pre_key(&mut self, id: PreKeyId) -> Result<()> {
        self.delete_prekey(id.into())
    }
}

#[async_trait]
impl SignedPreKeyStore for SignalStore {
    async fn get_signed_pre_key(&self, id: SignedPreKeyId) -> Result<SignedPreKeyRecord> {
        self.read_id(
            c"SELECT record FROM signed_prekeys WHERE id=?1",
            id.into(),
            SignedPreKeyRecord::deserialize,
        )?
        .ok_or(SignalProtocolError::InvalidSignedPreKeyId)
    }

    async fn save_signed_pre_key(
        &mut self,
        id: SignedPreKeyId,
        record: &SignedPreKeyRecord,
    ) -> Result<()> {
        self.write_id(
            c"INSERT INTO signed_prekeys(id,record) VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET record=excluded.record",
            id.into(),
            &record.serialize()?,
        )
    }
}

#[async_trait]
impl SenderKeyStore for SignalStore {
    async fn store_sender_key(
        &mut self,
        name: &SenderKeyName,
        mut record: SenderKeyRecord,
    ) -> Result<()> {
        record.waive_counter_lease()?;
        self.write(
            c"INSERT INTO sender_keys(name,record) VALUES(?1,?2) ON CONFLICT(name) DO UPDATE SET record=excluded.record",
            name.cache_key(),
            &record.serialize()?,
        )
    }

    async fn load_sender_key(&self, name: &SenderKeyName) -> Result<Option<SenderKeyRecord>> {
        self.read(
            c"SELECT record FROM sender_keys WHERE name=?1",
            name.cache_key(),
            |bytes| {
                let mut record = SenderKeyRecord::deserialize(bytes)?;
                record.waive_counter_lease()?;
                Ok(record)
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::StdRng;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use wacore::libsignal::protocol::{
        create_sender_key_distribution_message, group_decrypt, group_encrypt, message_encrypt,
        process_prekey_bundle, process_sender_key_distribution_message, KeyPair, PreKeyBundle,
        PreKeySignalMessage, SignalMessage, Timestamp,
    };

    static NEXT: AtomicU32 = AtomicU32::new(0);

    struct Peer {
        path: PathBuf,
        store: SignalStore,
        identity: IdentityKeyPair,
        address: ProtocolAddress,
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            let _ = std::fs::remove_file(self.path.with_extension("db-journal"));
        }
    }

    impl Peer {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "signal-store-{}-{}.db",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let identity = IdentityKeyPair::generate(&mut rng());
            Self {
                store: SignalStore::new(&Database::open(&path).unwrap(), identity.clone(), 5),
                path,
                identity,
                address: ProtocolAddress::new(name, 0.into()),
            }
        }

        fn reopen(&mut self) {
            self.store = SignalStore::new(
                &Database::open(&self.path).unwrap(),
                self.identity.clone(),
                5,
            );
        }

        fn bundle(&self) -> PreKeyBundle {
            let mut rng = rng();
            let (one_time, signed) = (KeyPair::generate(&mut rng), KeyPair::generate(&mut rng));
            let signature = self
                .identity
                .private_key()
                .calculate_signature(&signed.public_key.serialize(), &mut rng)
                .unwrap();
            let mut store = self.store.clone();
            poll_ready(store.save_pre_key(7.into(), &PreKeyRecord::new(7.into(), &one_time)))
                .unwrap()
                .unwrap();
            let record = <SignedPreKeyRecord as GenericSignedPreKey>::new(
                1.into(),
                Timestamp::from_epoch_millis(0),
                &signed,
                &signature,
            );
            poll_ready(store.save_signed_pre_key(1.into(), &record))
                .unwrap()
                .unwrap();
            PreKeyBundle::new(
                5,
                0.into(),
                Some((7.into(), one_time.public_key)),
                1.into(),
                signed.public_key,
                signature.to_vec(),
                *self.identity.identity_key(),
            )
            .unwrap()
        }

        fn connect(&self, other: &Peer) {
            let (mut sessions, mut identities) = (self.store.clone(), self.store.clone());
            self.store
                .database
                .transaction(|| {
                    poll_ready(process_prekey_bundle(
                        &other.address,
                        &mut sessions,
                        &mut identities,
                        &other.bundle(),
                        &mut rng(),
                        UsePQRatchet::No,
                    ))?
                })
                .unwrap();
        }

        fn send(&self, other: &Peer, text: &[u8]) -> CiphertextMessage {
            let (mut sessions, mut identities) = (self.store.clone(), self.store.clone());
            let message = self
                .store
                .database
                .transaction(|| {
                    poll_ready(message_encrypt(
                        text,
                        &other.address,
                        &mut sessions,
                        &mut identities,
                    ))?
                })
                .unwrap();
            rewire(&message)
        }

        fn receive(&self, other: &Peer, message: &CiphertextMessage) -> Result<Vec<u8>> {
            self.store
                .receive(&other.address, message, &mut rng(), |result| {
                    Ok(result.plaintext)
                })
        }

        fn count(&self, table: &str) -> i64 {
            let sql = CString::new(format!("SELECT count(*) FROM {table}")).unwrap();
            let connection = self.store.database.lock();
            let mut statement = connection.prepare(&sql).unwrap();
            assert!(statement.step().unwrap());
            statement.integer()
        }
    }

    fn rng() -> StdRng {
        rand::make_rng()
    }

    fn rewire(message: &CiphertextMessage) -> CiphertextMessage {
        match message {
            CiphertextMessage::PreKeySignalMessage(m) => CiphertextMessage::PreKeySignalMessage(
                PreKeySignalMessage::try_from(m.serialized()).unwrap(),
            ),
            CiphertextMessage::SignalMessage(m) => {
                CiphertextMessage::SignalMessage(SignalMessage::try_from(m.serialized()).unwrap())
            }
            _ => unreachable!(),
        }
    }

    fn counter(message: &CiphertextMessage) -> u32 {
        match message {
            CiphertextMessage::PreKeySignalMessage(m) => m.message().counter(),
            CiphertextMessage::SignalMessage(m) => m.counter(),
            _ => unreachable!(),
        }
    }

    fn is_prekey(message: &CiphertextMessage) -> bool {
        matches!(message, CiphertextMessage::PreKeySignalMessage(_))
    }

    #[test]
    fn round_trip_survives_reopen_without_burning_counters() {
        let (mut alice, mut bob) = (Peer::new("alice"), Peer::new("bob"));
        alice.connect(&bob);
        for expected in 0..3 {
            let message = alice.send(&bob, b"oi");
            assert!(is_prekey(&message));
            assert_eq!(counter(&message), expected);
            assert_eq!(bob.receive(&alice, &message).unwrap(), b"oi");
            alice.reopen();
            bob.reopen();
        }
        assert_eq!(bob.count("prekeys"), 0);
        for round in 0..20 {
            for expected in 0..3 {
                let message = bob.send(&alice, b"resposta");
                assert!(!is_prekey(&message));
                assert_eq!(counter(&message), expected);
                assert_eq!(alice.receive(&bob, &message).unwrap(), b"resposta");
            }
            for expected in 0..3 {
                let message = alice.send(&bob, b"msg");
                assert!(!is_prekey(&message));
                assert_eq!(counter(&message), expected, "round {round}");
                assert_eq!(bob.receive(&alice, &message).unwrap(), b"msg");
                assert!(matches!(
                    bob.receive(&alice, &message),
                    Err(SignalProtocolError::DuplicatedMessage(..))
                ));
            }
            alice.reopen();
            bob.reopen();
        }
    }

    #[test]
    fn out_of_order_messages_decrypt_after_reopen() {
        let (alice, mut bob) = (Peer::new("alice"), Peer::new("bob"));
        alice.connect(&bob);
        let messages: Vec<_> = (0..5u8).map(|n| alice.send(&bob, &[n])).collect();
        for index in [4, 0, 3, 1, 2] {
            assert_eq!(
                bob.receive(&alice, &messages[index]).unwrap(),
                [index as u8]
            );
            bob.reopen();
        }
    }

    #[test]
    fn failed_persist_rolls_back_session_identity_and_prekey() {
        let (alice, mut bob) = (Peer::new("alice"), Peer::new("bob"));
        alice.connect(&bob);
        let message = alice.send(&bob, b"oi");
        let failed: Result<()> =
            bob.store
                .receive(&alice.address, &message, &mut rng(), |result| {
                    assert_eq!(result.plaintext, b"oi");
                    assert_eq!(bob.count("sessions"), 1);
                    assert_eq!(bob.count("prekeys"), 0);
                    Err(state_error("persist failed"))
                });
        assert!(failed.is_err());
        bob.reopen();
        assert_eq!(bob.count("sessions"), 0);
        assert_eq!(bob.count("identities"), 0);
        assert_eq!(bob.count("prekeys"), 1);
        assert_eq!(bob.receive(&alice, &message).unwrap(), b"oi");
        assert_eq!(bob.count("prekeys"), 0);
    }

    #[test]
    fn missing_prekey_is_reported() {
        let (alice, bob) = (Peer::new("alice"), Peer::new("bob"));
        alice.connect(&bob);
        bob.store.delete_prekey(7).unwrap();
        assert!(matches!(
            bob.receive(&alice, &alice.send(&bob, b"oi")),
            Err(SignalProtocolError::InvalidPreKeyId)
        ));
        assert_eq!(bob.count("sessions"), 0);
    }

    #[test]
    fn process_abort_inside_transaction_is_recovered() {
        const PATH: &str = "SIGNAL_STORE_CRASH_PATH";
        const TEST: &str = "signal_store::tests::process_abort_inside_transaction_is_recovered";
        if let Some(path) = std::env::var_os(PATH) {
            let store = Database::open(Path::new(&path)).unwrap();
            let _: Result<()> = store.transaction(|| {
                store.with_raw(|raw| unsafe {
                    let sql = c"DELETE FROM prekeys; UPDATE sessions SET record=zeroblob(200000);";
                    let code = ffi::sqlite3_exec(
                        raw,
                        sql.as_ptr(),
                        None,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    );
                    assert_eq!(code, ffi::SQLITE_OK);
                });
                std::process::abort()
            });
        }
        let (alice, mut bob) = (Peer::new("alice"), Peer::new("bob"));
        alice.connect(&bob);
        let first = alice.send(&bob, b"1");
        bob.receive(&alice, &first).unwrap();
        let mut store = bob.store.clone();
        let spare = PreKeyRecord::new(8.into(), &KeyPair::generate(&mut rng()));
        poll_ready(store.save_pre_key(8.into(), &spare))
            .unwrap()
            .unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([TEST, "--exact", "--test-threads=1"])
            .env(PATH, &bob.path)
            .output()
            .unwrap()
            .status;
        assert!(!status.success());
        let journal = std::fs::metadata(bob.path.with_extension("db-journal")).unwrap();
        assert!(journal.len() > 0);
        drop(store);
        bob.reopen();
        assert_eq!(bob.count("prekeys"), 1);
        assert_eq!(bob.receive(&alice, &alice.send(&bob, b"2")).unwrap(), b"2");
    }

    #[test]
    fn other_threads_wait_for_the_transaction() {
        let peer = Peer::new("alice");
        let identity = *IdentityKeyPair::generate(&mut rng()).identity_key();
        let address = ProtocolAddress::new("bob", 0.into());
        let (sender, receiver) = std::sync::mpsc::channel();
        let mut other = peer.store.clone();
        let handle = peer
            .store
            .database
            .transaction(|| {
                let handle = thread::spawn(move || {
                    poll_ready(other.save_identity(&address, &identity))
                        .unwrap()
                        .unwrap();
                    sender.send(()).unwrap();
                });
                assert!(receiver
                    .recv_timeout(std::time::Duration::from_millis(200))
                    .is_err());
                assert_eq!(peer.count("identities"), 0);
                Ok::<_, SignalProtocolError>(handle)
            })
            .unwrap();
        handle.join().unwrap();
        assert_eq!(peer.count("identities"), 1);
    }

    #[test]
    fn nested_transaction_fails_and_outer_rolls_back() {
        let peer = Peer::new("alice");
        let result: Result<()> = peer.store.database.transaction(|| {
            peer.bundle();
            peer.store.database.transaction(|| Ok(()))
        });
        assert!(matches!(result, Err(SignalProtocolError::InvalidState(..))));
        assert_eq!(peer.count("prekeys"), 0);
        peer.bundle();
        assert_eq!(peer.count("prekeys"), 1);
    }

    #[test]
    fn identity_change_is_detected() {
        let peer = Peer::new("alice");
        let mut store = peer.store.clone();
        let address = ProtocolAddress::new("bob", 0.into());
        let keys: Vec<_> = (0..2)
            .map(|_| *IdentityKeyPair::generate(&mut rng()).identity_key())
            .collect();
        let mut save = |key| {
            poll_ready(store.save_identity(&address, key))
                .unwrap()
                .unwrap()
        };
        assert_eq!(save(&keys[0]), IdentityChange::NewOrUnchanged);
        assert_eq!(save(&keys[0]), IdentityChange::NewOrUnchanged);
        assert_eq!(save(&keys[1]), IdentityChange::ReplacedExisting);
        let loaded = poll_ready(peer.store.get_identity(&address))
            .unwrap()
            .unwrap();
        assert_eq!(loaded, Some(keys[1]));
    }

    #[test]
    fn sender_keys_round_trip_after_reopen() {
        let (mut alice, mut bob) = (Peer::new("alice"), Peer::new("bob"));
        let name = SenderKeyName::from_parts("grupo@g.us", alice.address.as_str());
        let mut sender = alice.store.clone();
        let distribution = poll_ready(create_sender_key_distribution_message(
            &name,
            &mut sender,
            &mut rng(),
        ))
        .unwrap()
        .unwrap();
        poll_ready(process_sender_key_distribution_message(
            &name,
            &distribution,
            &mut bob.store,
        ))
        .unwrap()
        .unwrap();
        drop(sender);
        for iteration in 0..5 {
            let message = poll_ready(group_encrypt(&mut alice.store, &name, b"oi", &mut rng()))
                .unwrap()
                .unwrap();
            assert_eq!(message.iteration(), iteration);
            let text = poll_ready(group_decrypt(message.serialized(), &mut bob.store, &name))
                .unwrap()
                .unwrap();
            assert_eq!(text, b"oi");
            alice.reopen();
            bob.reopen();
        }
    }
}
