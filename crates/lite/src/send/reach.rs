use super::*;
use wacore::send::{encrypt_for_devices_with_sessions_raw, EncryptForDevicesRaw, SessionPlan};

pub(crate) struct Reach {
    job: Job,
    person: Jid,
}

impl Reach {
    pub(crate) fn new(id: String, person: Jid) -> Self {
        Reach {
            job: Job::new(id, None),
            person,
        }
    }

    pub(crate) fn person(&self) -> &Jid {
        &self.person
    }

    pub(crate) fn devices(&self) -> &[Jid] {
        &self.job.targets
    }

    pub(crate) fn next(&mut self, signal: &SignalStore) -> Result<Option<Stage>> {
        let database = signal.database();
        self.person = canonical(database, &self.person)?;
        if self.person.is_pn() && !self.job.asked_lid {
            self.job.asked_lid = true;
            let query = LidQuerySpec::new(vec![self.person.clone()], self.job.id.as_str());
            return Ok(Some(Stage::Lid(query)));
        }
        if !self.person.is_lid() {
            return Ok(None);
        }
        if self.job.people.is_empty() {
            self.job.people.push(self.person.clone());
        }
        if let Some(query) = self.job.missing_lists(database, &self.person)? {
            return Ok(Some(Stage::Devices(query)));
        }
        if self.job.targets.is_empty() {
            let ids = devices_of(database, &self.person)?.unwrap_or_default();
            self.job.targets = ids
                .into_iter()
                .map(|id| self.person.with_device(id))
                .collect();
        }
        Ok(self.job.missing_sessions(signal)?.map(Stage::Keys))
    }
}

pub(crate) fn encrypt_for(
    signal: &SignalStore,
    devices: &[Jid],
    message: &[u8],
) -> anyhow::Result<EncryptForDevicesRaw> {
    let (mut sessions, mut identities, mut prekeys, mut keys) = (
        signal.clone(),
        signal.clone(),
        signal.clone(),
        signal.clone(),
    );
    let mut stores = SignalStores {
        sender_key_store: &mut keys,
        session_store: &mut sessions,
        identity_store: &mut identities,
        prekey_store: &mut prekeys,
        signed_prekey_store: signal,
    };
    signal.database().transaction(|| {
        poll_ready(encrypt_for_devices_with_sessions_raw(
            &Inline,
            &mut stores,
            devices,
            message,
            SessionPlan::assume_ready(devices.len()),
        ))?
    })
}
