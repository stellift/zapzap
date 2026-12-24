use crate::receive::{learn, Update};
use crate::send::Value::Text;
use crate::send::{attribute, canonical, number};
use crate::signal_store::{Database, SignalStore};
use std::time::{Duration, Instant};
use wacore::iq::spec::IqSpec as _;
use wacore::iq::usync::{IsOnWhatsAppQueryType, IsOnWhatsAppSpec, IsOnWhatsAppUser};
use wacore::libsignal::protocol::error::Result;
use wacore::request::RequestUtils;
use wacore_binary::{Jid, Node, NodeRef};

const PATIENCE: Duration = Duration::from_secs(20);
const SHORTEST: usize = 8;
const LONGEST: usize = 15;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Purpose {
    Open,
    Call,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Here(Jid),
    Nowhere,
    Unknown,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub purpose: Purpose,
    pub digits: String,
    pub outcome: Outcome,
}

pub enum Answer {
    Asked(Node),
    Ready(Found),
}

struct Waiting {
    id: String,
    purpose: Purpose,
    digits: String,
    until: Instant,
}

#[derive(Default)]
pub struct Numbers {
    online: bool,
    waiting: Vec<Waiting>,
    queries: u32,
}

pub fn digits(name: &str) -> Option<String> {
    if name.chars().any(char::is_alphabetic) {
        return None;
    }
    let digits: String = name.chars().filter(char::is_ascii_digit).collect();
    (SHORTEST..=LONGEST)
        .contains(&digits.len())
        .then_some(digits)
}

fn known(database: &Database, phone: &Jid) -> Result<Option<Jid>> {
    let person = canonical(database, phone)?;
    if person != *phone {
        return Ok(Some(person));
    }
    let talked = number(
        database,
        c"SELECT 1 FROM messages WHERE chat=?1 LIMIT 1",
        &[Text(&person.to_string())],
    )?;
    Ok(talked.map(|_| person))
}

impl Numbers {
    pub fn connected(&mut self) {
        self.online = true;
    }

    pub fn disconnected(&mut self) {
        self.online = false;
        for waiting in &mut self.waiting {
            waiting.until = Instant::now();
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.waiting.iter().map(|waiting| waiting.until).min()
    }

    pub fn cancel(&mut self, purpose: Purpose) {
        self.waiting.retain(|waiting| waiting.purpose != purpose);
    }

    pub fn ask(&mut self, signal: &SignalStore, purpose: Purpose, digits: &str) -> Result<Answer> {
        self.cancel(purpose);
        let phone = Jid::pn(digits);
        let found = |outcome| Found {
            purpose,
            digits: digits.into(),
            outcome,
        };
        if let Some(person) = known(signal.database(), &phone)? {
            return Ok(Answer::Ready(found(Outcome::Here(person))));
        }
        if !self.online {
            return Ok(Answer::Ready(found(Outcome::Unknown)));
        }
        self.queries += 1;
        let id = format!("n{}", self.queries);
        let query = spec(&phone, &id).build_iq();
        let node = RequestUtils::new(String::new()).build_iq_node(query, Some(id.clone()));
        self.waiting.push(Waiting {
            id,
            purpose,
            digits: digits.into(),
            until: Instant::now() + PATIENCE,
        });
        Ok(Answer::Asked(node))
    }

    pub fn handle(
        &mut self,
        signal: &SignalStore,
        node: &NodeRef<'_>,
        updates: &mut Vec<Update>,
    ) -> Result<Option<Found>> {
        if node.tag != "iq" {
            return Ok(None);
        }
        let id = attribute(node, "id");
        let place = self
            .waiting
            .iter()
            .position(|waiting| id.as_ref() == Some(&waiting.id));
        let Some(place) = place else {
            return Ok(None);
        };
        let waiting = self.waiting.remove(place);
        let found = |outcome| {
            Ok(Some(Found {
                purpose: waiting.purpose,
                digits: waiting.digits.clone(),
                outcome,
            }))
        };
        let good = attribute(node, "type").as_deref() == Some("result");
        let phone = Jid::pn(waiting.digits.as_str());
        let parsed = spec(&phone, &waiting.id).parse_response(node);
        let entries = match parsed {
            Ok(entries) if good => entries,
            Ok(_) => return found(Outcome::Unknown),
            Err(error) => {
                eprintln!("cannot look for a number: {error}");
                return found(Outcome::Unknown);
            }
        };
        let failed = entries.iter().any(|entry| entry.contact_error.is_some());
        let Some(entry) = entries.into_iter().find(|entry| entry.is_registered) else {
            return found(if failed {
                Outcome::Unknown
            } else {
                Outcome::Nowhere
            });
        };
        let person = entry.jid.to_non_ad();
        for other in [&entry.lid, &entry.pn_jid].into_iter().flatten() {
            learn(signal.database(), &person, &other.to_non_ad(), updates)?;
        }
        found(Outcome::Here(canonical(signal.database(), &person)?))
    }

    pub fn expired(&mut self) -> Option<Found> {
        let now = Instant::now();
        let place = self
            .waiting
            .iter()
            .position(|waiting| waiting.until <= now)?;
        let waiting = self.waiting.remove(place);
        Some(Found {
            purpose: waiting.purpose,
            digits: waiting.digits,
            outcome: Outcome::Unknown,
        })
    }
}

fn spec(phone: &Jid, id: &str) -> IsOnWhatsAppSpec {
    let user = IsOnWhatsAppUser {
        jid: phone.clone(),
        known_lid: None,
    };
    IsOnWhatsAppSpec::new(vec![user], id, IsOnWhatsAppQueryType::Pn)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::run;
    use crate::send::tests::{node, value, Side, ALICE, ALICE_LID, ME, ME_LID};
    use wacore_binary::builder::NodeBuilder;

    fn asked(numbers: &mut Numbers, me: &Side, purpose: Purpose) -> String {
        match numbers.ask(&me.signal, purpose, ALICE).unwrap() {
            Answer::Asked(node) => value(&node, "id").unwrap(),
            Answer::Ready(found) => panic!("{found:?}"),
        }
    }

    fn reply(id: &str, user: Node) -> Node {
        let usync = node(
            "usync",
            &[("mode", "query"), ("context", "interactive")],
            vec![node("list", &[], vec![user])],
        );
        node("iq", &[("id", id), ("type", "result")], vec![usync])
    }

    fn contact(kind: &'static str) -> Node {
        NodeBuilder::new("contact").attr("type", kind).build()
    }

    fn get(numbers: &mut Numbers, me: &Side, node: &Node) -> Option<Outcome> {
        let found = numbers.handle(&me.signal, &node.as_node_ref(), &mut Vec::new());
        found.unwrap().map(|found| found.outcome)
    }

    #[test]
    fn a_number_is_looked_for_once_and_then_known() {
        let me = Side::new(ME, ME_LID, 7);
        let mut numbers = Numbers::default();
        numbers.connected();
        let id = asked(&mut numbers, &me, Purpose::Open);
        assert!(numbers.deadline().is_some());
        let phone = Jid::pn(ALICE).to_string();
        let lid = Jid::lid(ALICE_LID).to_string();
        let user = |kind| {
            let lid = node("lid", &[("val", &lid)], vec![]);
            node("user", &[("jid", &phone)], vec![contact(kind), lid])
        };
        assert_eq!(get(&mut numbers, &me, &reply("other", user("in"))), None);
        let here = Some(Outcome::Here(Jid::lid(ALICE_LID)));
        assert_eq!(get(&mut numbers, &me, &reply(&id, user("in"))), here);
        assert_eq!(numbers.deadline(), None);
        let again = numbers.ask(&me.signal, Purpose::Call, ALICE).unwrap();
        let Answer::Ready(found) = again else {
            panic!("asked again");
        };
        assert_eq!(Some(found.outcome), here);
    }

    #[test]
    fn a_number_that_does_not_exist_is_told_apart_from_an_error() {
        let me = Side::new(ME, ME_LID, 7);
        let mut numbers = Numbers::default();
        numbers.connected();
        let phone = Jid::pn(ALICE).to_string();
        let id = asked(&mut numbers, &me, Purpose::Open);
        let out = node("user", &[("jid", &phone)], vec![contact("out")]);
        let nowhere = Some(Outcome::Nowhere);
        assert_eq!(get(&mut numbers, &me, &reply(&id, out)), nowhere);
        let id = asked(&mut numbers, &me, Purpose::Open);
        let nameless = node("user", &[], vec![contact("out")]);
        assert_eq!(get(&mut numbers, &me, &reply(&id, nameless)), nowhere);
        let id = asked(&mut numbers, &me, Purpose::Open);
        let error = node("iq", &[("id", &id), ("type", "error")], vec![]);
        assert_eq!(get(&mut numbers, &me, &error), Some(Outcome::Unknown));
    }

    #[test]
    fn silence_a_lost_connection_and_giving_up_end_the_search() {
        let me = Side::new(ME, ME_LID, 7);
        let mut numbers = Numbers::default();
        let offline = numbers.ask(&me.signal, Purpose::Open, ALICE).unwrap();
        assert!(matches!(offline, Answer::Ready(found) if found.outcome == Outcome::Unknown));
        numbers.connected();
        asked(&mut numbers, &me, Purpose::Call);
        numbers.cancel(Purpose::Call);
        assert_eq!(numbers.deadline(), None);
        asked(&mut numbers, &me, Purpose::Call);
        asked(&mut numbers, &me, Purpose::Open);
        asked(&mut numbers, &me, Purpose::Open);
        assert!(numbers.expired().is_none());
        numbers.disconnected();
        let ended = [numbers.expired().unwrap(), numbers.expired().unwrap()];
        assert_eq!(
            ended.map(|found| found.purpose),
            [Purpose::Call, Purpose::Open]
        );
        assert!(numbers.expired().is_none());
        let chat = Jid::pn(ALICE).to_string();
        let sql = c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES(?1, ?1, 'A1', 1, 0, 'oi')";
        run(me.signal.database(), sql, &[Text(&chat)]).unwrap();
        let known = numbers.ask(&me.signal, Purpose::Open, ALICE).unwrap();
        assert!(
            matches!(known, Answer::Ready(found) if found.outcome == Outcome::Here(Jid::pn(ALICE)))
        );
    }

    #[test]
    fn only_numbers_are_numbers() {
        assert_eq!(
            digits("+55 (11) 90000-0002").as_deref(),
            Some("5511900000002")
        );
        assert_eq!(digits("Ana 11900000002"), None);
        assert_eq!(digits("1234567"), None);
        assert_eq!(digits("1234567890123456"), None);
        assert_eq!(digits(""), None);
    }
}
