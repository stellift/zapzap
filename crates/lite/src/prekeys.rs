use rand::rngs::StdRng;
use wacore::iq::prekeys::PreKeyUploadSpec;
use wacore::libsignal::protocol::error::Result;
use wacore::libsignal::protocol::{
    GenericSignedPreKey, KeyPair, PublicKey, SignedPreKeyRecord, SignedPreKeyStore, Timestamp,
};
use wacore::libsignal::store::record_helpers::encode_pre_key_record_to;
use wacore::store::Device;

use crate::signal_store::{poll_ready, state_error, SignalStore};

pub const BATCH: usize = 50;
pub const MINIMUM: usize = 5;
const LAST_ID: i64 = 0xFF_FFFF;

fn insert(store: &SignalStore, count: usize) -> Result<Vec<(u32, PublicKey)>> {
    let mut rng: StdRng = rand::make_rng();
    let mut keys = Vec::with_capacity(count);
    let mut record = Vec::new();
    let connection = store.database().lock();
    let mut next = {
        let mut statement =
            connection.prepare(c"SELECT seq FROM sqlite_sequence WHERE name='prekeys'")?;
        if statement.step()? {
            statement.integer() + 1
        } else {
            1
        }
    };
    for _ in 0..count {
        if next > LAST_ID {
            return Err(state_error("prekey ids exhausted"));
        }
        let id = next as u32;
        let pair = KeyPair::generate(&mut rng);
        record.clear();
        encode_pre_key_record_to(id, &pair, &mut record);
        let mut statement = connection.prepare(c"INSERT INTO prekeys(id,record) VALUES(?1,?2)")?;
        statement.bind_id(1, id)?;
        statement.bind_blob(2, &record)?;
        statement.step()?;
        drop(statement);
        keys.push((id, pair.public_key));
        next += 1;
    }
    Ok(keys)
}

pub fn generate(store: &SignalStore, count: usize) -> Result<Vec<(u32, PublicKey)>> {
    store.database().transaction(|| insert(store, count))
}

pub fn prepare(store: &SignalStore, device: &Device, count: usize) -> Result<PreKeyUploadSpec> {
    let signed = SignedPreKeyRecord::new(
        device.signed_pre_key_id.into(),
        Timestamp::from_epoch_millis(0),
        &device.signed_pre_key,
        &device.signed_pre_key_signature,
    );
    let keys = store.database().transaction(|| {
        poll_ready(
            store
                .clone()
                .save_signed_pre_key(device.signed_pre_key_id.into(), &signed),
        )??;
        insert(store, count.clamp(MINIMUM, u16::MAX.into()))
    })?;
    Ok(PreKeyUploadSpec::new(
        device.registration_id,
        device.identity_key.public_key,
        device.signed_pre_key_id,
        device.signed_pre_key.public_key,
        device.signed_pre_key_signature.to_vec(),
        keys,
    ))
}

pub fn confirm(store: &SignalStore, spec: &PreKeyUploadSpec) -> Result<()> {
    let (Some((first, _)), Some((last, _))) = (spec.pre_keys.first(), spec.pre_keys.last()) else {
        return Ok(());
    };
    let connection = store.database().lock();
    let mut statement =
        connection.prepare(c"UPDATE prekeys SET uploaded=1 WHERE id BETWEEN ?1 AND ?2")?;
    statement.bind_id(1, *first)?;
    statement.bind_id(2, *last)?;
    statement.step().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal_store::Database;
    use libsqlite3_sys as ffi;
    use std::ffi::CStr;
    use wacore::iq::spec::IqSpec;
    use wacore::libsignal::protocol::PreKeyStore;

    struct File(std::path::PathBuf);

    impl File {
        fn new(name: &str) -> Self {
            let name = format!("prekeys-{}-{name}.db", std::process::id());
            Self(std::env::temp_dir().join(name))
        }
    }

    impl Drop for File {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(self.0.with_extension("db-journal"));
        }
    }

    fn number(database: &Database, sql: &CStr) -> i64 {
        let connection = database.lock();
        let mut statement = connection.prepare(sql).unwrap();
        assert!(statement.step().unwrap());
        statement.integer()
    }

    #[test]
    fn keys_are_durable_before_the_spec_is_returned() {
        let file = File::new("durable");
        let device = Device::new();
        let store = SignalStore::for_device(&Database::open(&file.0).unwrap(), &device);
        let spec = prepare(&store, &device, BATCH).unwrap();
        assert_eq!(spec.pre_keys.len(), BATCH);
        let other = SignalStore::for_device(&Database::open(&file.0).unwrap(), &device);
        for (id, key) in &spec.pre_keys {
            let record = poll_ready(other.get_pre_key((*id).into()))
                .unwrap()
                .unwrap();
            assert_eq!(&record.public_key().unwrap(), key);
            assert_eq!(&record.key_pair().unwrap().public_key, key);
        }
        let signed = poll_ready(other.get_signed_pre_key(device.signed_pre_key_id.into()))
            .unwrap()
            .unwrap();
        assert_eq!(
            signed.public_key().unwrap(),
            device.signed_pre_key.public_key
        );
        assert_eq!(signed.signature().unwrap(), device.signed_pre_key_signature);
        let mut wire = Vec::new();
        assert!(spec.encode_iq_direct("1", &mut wire).unwrap());
        let node = wacore_binary::util::unpack(&wire).unwrap();
        let node = wacore_binary::marshal::unmarshal_ref(&node).unwrap();
        let list = node.get_optional_child("list").unwrap();
        assert_eq!(list.get_children_by_tag("key").count(), BATCH);
    }

    #[test]
    fn ids_are_never_reused_even_after_every_key_is_consumed() {
        let file = File::new("reuse");
        let device = Device::new();
        let store = SignalStore::for_device(&Database::open(&file.0).unwrap(), &device);
        let first = prepare(&store, &device, 10).unwrap();
        for (id, _) in &first.pre_keys {
            poll_ready(store.clone().remove_pre_key((*id).into()))
                .unwrap()
                .unwrap();
        }
        drop(store);
        let database = Database::open(&file.0).unwrap();
        let store = SignalStore::for_device(&database, &device);
        let second = prepare(&store, &device, 10).unwrap();
        assert_eq!(second.pre_keys[0].0, first.pre_keys[9].0 + 1);
        assert_eq!(generate(&store, 1).unwrap()[0].0, second.pre_keys[9].0 + 1);
    }

    #[test]
    fn confirm_marks_only_the_batch_and_does_not_revive_consumed_keys() {
        let file = File::new("confirm");
        let device = Device::new();
        let database = Database::open(&file.0).unwrap();
        let store = SignalStore::for_device(&database, &device);
        let abandoned = prepare(&store, &device, 5).unwrap();
        let sent = prepare(&store, &device, 5).unwrap();
        poll_ready(store.clone().remove_pre_key(sent.pre_keys[0].0.into()))
            .unwrap()
            .unwrap();
        confirm(&store, &sent).unwrap();
        assert_eq!(number(&database, c"SELECT count(*) FROM prekeys"), 9);
        assert_eq!(number(&database, c"SELECT sum(uploaded) FROM prekeys"), 4);
        assert_eq!(
            number(&database, c"SELECT max(id) FROM prekeys WHERE uploaded=0"),
            i64::from(abandoned.pre_keys[4].0)
        );
    }

    #[test]
    fn exhausted_ids_roll_back() {
        let file = File::new("exhausted");
        let device = Device::new();
        let database = Database::open(&file.0).unwrap();
        let store = SignalStore::for_device(&database, &device);
        generate(&store, 1).unwrap();
        database.with_raw(|raw| unsafe {
            let sql = c"UPDATE sqlite_sequence SET seq=16777213 WHERE name='prekeys'";
            let null = std::ptr::null_mut();
            assert_eq!(
                ffi::sqlite3_exec(raw, sql.as_ptr(), None, null, null.cast()),
                0
            );
        });
        assert!(generate(&store, 3).is_err());
        assert_eq!(number(&database, c"SELECT count(*) FROM prekeys"), 1);
        assert_eq!(generate(&store, 2).unwrap()[1].0, 0xFF_FFFF);
    }
}
