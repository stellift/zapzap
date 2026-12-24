use crate::appstate::tell_phone;
use crate::send::Value::Text;
use crate::send::{canonical, texts, wire_chat};
use crate::signal_store::SignalStore;
use std::time::{Duration, Instant};
use wa::message::peer_data_operation_request_message::HistorySyncOnDemandRequest;
use wa::message::{PeerDataOperationRequestMessage, PeerDataOperationRequestType, ProtocolMessage};
use wacore::libsignal::protocol::error::Result;
use wacore::store::Device;
use wacore_binary::{Jid, Node};
use waproto::whatsapp as wa;

const PATIENCE: Duration = Duration::from_secs(30);
const COUNT: i32 = 50;

#[derive(Debug, Clone, PartialEq)]
pub struct Wanted {
    pub chat: Jid,
    pub anchor: String,
    request: String,
    until: Instant,
}

pub enum Answer {
    Asked(Node),
    Waiting,
    Nothing,
}

#[derive(Default)]
pub struct Older {
    online: bool,
    waiting: Vec<Wanted>,
}

impl Older {
    pub fn connected(&mut self) {
        self.waiting.clear();
        self.online = true;
    }

    pub fn disconnected(&mut self) {
        self.waiting.clear();
        self.online = false;
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.waiting.iter().map(|wanted| wanted.until).min()
    }

    pub fn ask(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        anchor: &str,
    ) -> Result<Answer> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        if self.waiting.iter().any(|wanted| wanted.chat == chat) {
            return Ok(Answer::Waiting);
        }
        let row = texts(
            database,
            c"SELECT from_me || ' ' || ts FROM messages WHERE chat=?1 AND id=?2 LIMIT 1",
            &[Text(&chat.to_string()), Text(anchor)],
        )?
        .pop();
        let found = row.as_deref().and_then(|row| row.split_once(' '));
        let Some((from_me, ts)) = found.filter(|_| self.online) else {
            return Ok(Answer::Nothing);
        };
        let request = HistorySyncOnDemandRequest {
            chat_jid: Some(wire_chat(database, device, &chat)?.to_string()),
            oldest_msg_id: Some(anchor.into()),
            oldest_msg_from_me: Some(from_me == "1"),
            oldest_msg_timestamp_ms: Some(ts.parse::<i64>().unwrap_or(0) * 1000),
            on_demand_msg_count: Some(COUNT),
            ..Default::default()
        };
        let content = ProtocolMessage {
            r#type: Some(wa::message::protocol_message::Type::PEER_DATA_OPERATION_REQUEST_MESSAGE),
            peer_data_operation_request_message: Some(PeerDataOperationRequestMessage {
                peer_data_operation_request_type: Some(
                    PeerDataOperationRequestType::HISTORY_SYNC_ON_DEMAND,
                ),
                history_sync_on_demand_request: Some(request).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        let (request, node) = match tell_phone(signal, device, content) {
            Ok(Some(sent)) => sent,
            Ok(None) => return Ok(Answer::Nothing),
            Err(error) => {
                eprintln!("cannot ask the phone for older messages: {error:#}");
                return Ok(Answer::Nothing);
            }
        };
        self.waiting.push(Wanted {
            chat,
            anchor: anchor.into(),
            request,
            until: Instant::now() + PATIENCE,
        });
        Ok(Answer::Asked(node))
    }

    pub fn arrived(&mut self, request: &str) -> Option<Wanted> {
        let place = match request {
            "" => (self.waiting.len() == 1).then_some(0),
            _ => self
                .waiting
                .iter()
                .position(|wanted| wanted.request == request),
        };
        place.map(|place| self.waiting.remove(place))
    }

    pub fn expired(&mut self) -> Option<Wanted> {
        let now = Instant::now();
        let place = self.waiting.iter().position(|wanted| wanted.until <= now)?;
        Some(self.waiting.remove(place))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::run;
    use crate::send::tests::{child, value, Side, ALICE, ALICE_LID, ME, ME_LID};
    use crate::send::Value::Number;
    use crate::signal_store::Database;
    use wacore::libsignal::protocol::{
        CiphertextMessage, PreKeySignalMessage, SignalProtocolError,
    };
    use wacore::messages::MessageUtils;
    use wacore::types::jid::JidExt as _;

    fn write(database: &Database, chat: &Jid, id: &str, ts: u32) {
        let chat = chat.to_string();
        run(
            database,
            c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES(?1, ?1, ?2, ?3, 0, 'oi')",
            &[Text(&chat), Text(id), Number(ts)],
        )
        .unwrap();
    }

    fn sides() -> (Side, Side) {
        let me = Side::new(ME, ME_LID, 7);
        let mut phone = Side::new(ME, ME_LID, 0);
        for (lid, pn) in [(ME_LID, ME), (ALICE_LID, ALICE)] {
            let (lid, pn) = (Jid::lid(lid), Jid::pn(pn));
            crate::receive::learn(me.signal.database(), &lid, &pn, &mut Vec::new()).unwrap();
        }
        me.meet(&mut phone);
        write(me.signal.database(), &Jid::lid(ALICE_LID), "A1", 1_000);
        (me, phone)
    }

    fn open(phone: &Side, me: &Side, node: &Node) -> wa::Message {
        let enc = child(node, &["enc"]).as_node_ref();
        let sealed = PreKeySignalMessage::try_from(enc.content_bytes().unwrap()).unwrap();
        let address = me.device.lid.as_ref().unwrap().to_protocol_address();
        let mut plain = Vec::new();
        let sealed = CiphertextMessage::PreKeySignalMessage(sealed);
        phone
            .signal
            .receive(
                &address,
                &sealed,
                &mut rand::make_rng::<rand::rngs::StdRng>(),
                |opened| {
                    plain = opened.plaintext;
                    Ok::<_, SignalProtocolError>(())
                },
            )
            .unwrap();
        let bytes = MessageUtils::unpad_message_ref(&plain, 2).unwrap();
        waproto::codec::message_decode(bytes).unwrap()
    }

    fn ask(older: &mut Older, me: &Side, anchor: &str) -> Answer {
        let alice = Jid::pn(ALICE);
        older.ask(&me.signal, &me.device, &alice, anchor).unwrap()
    }

    #[test]
    fn the_phone_is_asked_for_what_comes_before() {
        let (me, phone) = sides();
        let mut older = Older::default();
        older.connected();
        let Answer::Asked(node) = ask(&mut older, &me, "A1") else {
            panic!("nobody was asked");
        };
        assert_eq!(value(&node, "category").as_deref(), Some("peer"));
        assert_eq!(value(&node, "to"), Some(Jid::pn(ME).to_string()));
        let message = open(&phone, &me, &node);
        let content = message.protocol_message.as_option().unwrap();
        let asked = content
            .peer_data_operation_request_message
            .as_option()
            .unwrap();
        assert_eq!(
            asked.peer_data_operation_request_type,
            Some(PeerDataOperationRequestType::HISTORY_SYNC_ON_DEMAND)
        );
        let asked = asked.history_sync_on_demand_request.as_option().unwrap();
        assert_eq!(asked.oldest_msg_id.as_deref(), Some("A1"));
        assert_eq!(asked.oldest_msg_from_me, Some(false));
        assert_eq!(asked.oldest_msg_timestamp_ms, Some(1_000_000));
        assert_eq!(asked.on_demand_msg_count, Some(COUNT));
        let chat: Jid = asked.chat_jid.as_deref().unwrap().parse().unwrap();
        assert_eq!(chat.user, ALICE);

        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Waiting));
        assert!(older.arrived("another request").is_none());
        let id = value(&node, "id").unwrap();
        let wanted = older.arrived(&id).unwrap();
        assert_eq!(wanted.chat, Jid::lid(ALICE_LID));
        assert_eq!(wanted.anchor, "A1");
        assert!(older.arrived(&id).is_none() && older.deadline().is_none());
        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Asked(_)));
        assert!(older.arrived("").is_some());
    }

    #[test]
    fn nobody_is_asked_without_a_connection_a_message_or_a_phone() {
        let (me, _phone) = sides();
        let mut older = Older::default();
        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Nothing));
        older.connected();
        assert!(matches!(ask(&mut older, &me, "A9"), Answer::Nothing));
        let fresh = Side::new(ME, ME_LID, 7);
        write(fresh.signal.database(), &Jid::pn(ALICE), "A1", 1_000);
        assert!(matches!(ask(&mut older, &fresh, "A1"), Answer::Nothing));
        assert!(older.deadline().is_none());
    }

    #[test]
    fn a_silent_phone_is_not_waited_for_forever() {
        let (me, _phone) = sides();
        let mut older = Older::default();
        older.connected();
        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Asked(_)));
        assert!(older.expired().is_none());
        assert!(older.deadline().unwrap() > Instant::now() + PATIENCE / 2);
        older.waiting[0].until = Instant::now();
        assert_eq!(older.expired().unwrap().anchor, "A1");
        assert!(older.expired().is_none());
        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Asked(_)));
        older.disconnected();
        assert!(older.deadline().is_none());
        assert!(matches!(ask(&mut older, &me, "A1"), Answer::Nothing));
    }
}
