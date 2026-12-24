use std::time::Duration;
use wacore::protocol::nack::NackReason;
use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, JidExt as _, Node, NodeRef};

const SILENT: [&str; 10] = [
    "ack",
    "iq",
    "message",
    "presence",
    "chatstate",
    "ib",
    "success",
    "failure",
    "stream:error",
    "xmlstreamend",
];

pub fn open(packet: &[u8]) -> Option<Vec<u8>> {
    let opened = wacore_binary::util::unpack(packet).and_then(|data| {
        wacore_binary::marshal::unmarshal_ref(&data)?;
        Ok(data.into_owned())
    });
    opened
        .map_err(|error| eprintln!("cannot read a packet: {error}"))
        .ok()
}

pub fn is_message(node: &NodeRef<'_>) -> bool {
    node.tag == "message" || node.tag == "status" && from_status(node)
}

fn from_status(node: &NodeRef<'_>) -> bool {
    let from = node.attrs().optional_jid("from");
    from.is_some_and(|from| from.is_status_broadcast())
}

fn copy(mut builder: NodeBuilder, node: &NodeRef<'_>, keys: &[&'static str]) -> NodeBuilder {
    for key in keys {
        if let Some(value) = node.get_attr(key) {
            builder = builder.attr(*key, value.to_node_value());
        }
    }
    builder
}

pub fn answer(node: &NodeRef<'_>, own: Option<&Jid>) -> Option<Node> {
    if is_message(node) || SILENT.contains(&node.tag.as_ref()) {
        return None;
    }
    let from = node.get_attr("from")?;
    let builder = NodeBuilder::new("ack")
        .attr("class", node.tag.to_string())
        .attr("id", node.get_attr("id")?.to_node_value())
        .attr("to", from.to_node_value());
    if !matches!(node.tag.as_ref(), "receipt" | "notification" | "call") {
        let builder = builder
            .attr("from", own?)
            .attr("error", NackReason::UnrecognizedStanza.code());
        return Some(copy(builder, node, &["participant", "type"]).build());
    }
    let mut keys = vec!["recipient"];
    let person = node.get_attr("participant");
    if node.tag != "receipt" || person.is_some_and(|person| person.as_str() != from.as_str()) {
        keys.push("participant");
    }
    let kind = node.get_attr("type").map(|kind| kind.as_str());
    let identity = node.tag == "notification"
        && kind.as_deref() == Some("encrypt")
        && node.get_optional_child("identity").is_some();
    if !identity {
        keys.push("type");
    }
    Some(copy(builder, node, &keys).build())
}

pub fn pong(node: &NodeRef<'_>) -> Option<Node> {
    let attribute = |key: &str| node.get_attr(key).map(|value| value.as_str());
    let asks = attribute("type").is_none_or(|kind| kind == "get");
    let ping = node.get_optional_child("ping").is_some()
        || attribute("xmlns").is_some_and(|name| name == "urn:xmpp:ping");
    if node.tag != "iq" || !asks || !ping {
        return None;
    }
    let builder = NodeBuilder::new("iq")
        .attr("to", node.get_attr("from")?.to_node_value())
        .attr("type", "result");
    Some(copy(builder, node, &["id"]).build())
}

#[derive(Debug, PartialEq)]
pub enum End {
    Reconnect,
    Unlinked,
    Wait(Duration, &'static str),
}

const CROWDED: Duration = Duration::from_secs(60);
const REPLACED: Duration = Duration::from_secs(5 * 60);
const BANNED: Duration = Duration::from_secs(60 * 60);
const LONGEST_BAN: u64 = 24 * 60 * 60;

pub fn ending(node: &NodeRef<'_>) -> Option<End> {
    let attribute = |key: &str| node.get_attr(key).map(|value| value.as_str());
    if node.tag == "failure" {
        return match attribute("reason").as_deref() {
            Some("401" | "403" | "406") => Some(End::Unlinked),
            Some("402") => {
                let left = attribute("expire").and_then(|left| left.parse().ok());
                let left = left.map_or(BANNED, |left: u64| {
                    Duration::from_secs(left.clamp(CROWDED.as_secs(), LONGEST_BAN))
                });
                Some(End::Wait(
                    left,
                    "O WhatsApp bloqueou esta conta por um tempo.",
                ))
            }
            _ => None,
        };
    }
    if node.tag != "stream:error" {
        return None;
    }
    let conflict = node.get_optional_child("conflict");
    let conflict = conflict.and_then(|conflict| conflict.get_attr("type"));
    let code = attribute("code");
    let replaced = match &conflict {
        Some(kind) => kind.as_str() == "replaced",
        None => code.as_deref() == Some("409"),
    };
    Some(match code.as_deref() {
        _ if replaced => End::Wait(REPLACED, "Esta conta foi aberta em outro lugar."),
        _ if conflict.is_some() => End::Unlinked,
        Some("401" | "516") => End::Unlinked,
        Some("429") => End::Wait(CROWDED, "Sem conexão. Tentando de novo..."),
        _ => End::Reconnect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::tests::{node, value, ME};

    const PHONE: &str = "5511900000002@s.whatsapp.net";

    fn reply(asked: &Node) -> Option<Node> {
        answer(&asked.as_node_ref(), Some(&Jid::pn(ME)))
    }

    #[test]
    fn an_ack_says_where_the_stanza_was_going() {
        let attrs = [
            ("id", "R1"),
            ("from", PHONE),
            ("participant", PHONE),
            ("recipient", "5511900000009@s.whatsapp.net"),
            ("type", "read"),
        ];
        let ack = reply(&node("receipt", &attrs, vec![])).unwrap();
        assert_eq!(value(&ack, "class").as_deref(), Some("receipt"));
        assert_eq!(value(&ack, "id").as_deref(), Some("R1"));
        assert_eq!(value(&ack, "to").as_deref(), Some(PHONE));
        assert_eq!(value(&ack, "recipient").as_deref(), Some(attrs[3].1));
        assert_eq!(value(&ack, "type").as_deref(), Some("read"));
        assert_eq!(value(&ack, "participant"), None);
        let ack = reply(&node("notification", &attrs, vec![])).unwrap();
        assert_eq!(value(&ack, "participant").as_deref(), Some(PHONE));
    }

    #[test]
    fn a_changed_identity_is_acknowledged_without_a_type() {
        let attrs = [("id", "N1"), ("from", PHONE), ("type", "encrypt")];
        let changed = node(
            "notification",
            &attrs,
            vec![node("identity", &[], vec![])],
        );
        assert_eq!(value(&reply(&changed).unwrap(), "type"), None);
        let low = node("notification", &attrs, vec![node("count", &[], vec![])]);
        let ack = reply(&low).unwrap();
        assert_eq!(value(&ack, "type").as_deref(), Some("encrypt"));
    }

    #[test]
    fn an_unknown_stanza_is_refused_instead_of_ignored() {
        let attrs = [("id", "U1"), ("from", PHONE)];
        let ack = reply(&node("novelty", &attrs, vec![])).unwrap();
        assert_eq!(value(&ack, "class").as_deref(), Some("novelty"));
        assert_eq!(value(&ack, "error").as_deref(), Some("488"));
        assert!(reply(&node("status", &attrs, vec![])).is_some());
        assert!(reply(&node("novelty", &attrs[..1], vec![])).is_none());
        for tag in SILENT {
            assert!(reply(&node(tag, &attrs, vec![])).is_none(), "{tag}");
        }
        let status = [("id", "U2"), ("from", "status@broadcast")];
        let status = node("status", &status, vec![]);
        assert!(is_message(&status.as_node_ref()));
        assert!(reply(&status).is_none());
    }

    #[test]
    fn only_a_question_gets_a_pong() {
        let ping = |attrs: &[(&'static str, &str)], children| {
            let mut all = vec![("from", "s.whatsapp.net")];
            all.extend(attrs);
            pong(&node("iq", &all, children).as_node_ref())
        };
        let child = || vec![node("ping", &[], vec![])];
        let named = ("xmlns", "urn:xmpp:ping");
        let answer = ping(&[named, ("id", "7"), ("type", "get")], vec![]).unwrap();
        assert_eq!(value(&answer, "type").as_deref(), Some("result"));
        assert_eq!(value(&answer, "id").as_deref(), Some("7"));
        assert!(ping(&[], child()).is_some());
        assert!(ping(&[named, ("type", "result")], vec![]).is_none());
        assert!(ping(&[("type", "get")], vec![]).is_none());
    }
    #[test]
    fn only_a_removed_device_loses_its_account() {
        let end = |code: &str, conflict: Option<&str>| {
            let inside = conflict.map(|kind| node("conflict", &[("type", kind)], vec![]));
            let attrs = [("code", code)];
            let attrs = if code.is_empty() { &[][..] } else { &attrs };
            let error = node("stream:error", attrs, inside.into_iter().collect());
            ending(&error.as_node_ref()).unwrap()
        };
        for (code, conflict) in [("409", None), ("", Some("replaced")), ("401", Some("replaced"))] {
            assert!(matches!(end(code, conflict), End::Wait(REPLACED, _)), "{code}");
        }
        for (code, conflict) in [("401", None), ("516", None), ("", Some("device_removed"))] {
            assert_eq!(end(code, conflict), End::Unlinked, "{code}");
        }
        for code in ["515", "503", ""] {
            assert_eq!(end(code, None), End::Reconnect, "{code}");
        }
        assert!(matches!(end("429", None), End::Wait(CROWDED, _)));
    }

    #[test]
    fn a_ban_is_waited_out() {
        let end = |attrs: &[(&'static str, &str)]| {
            ending(&node("failure", attrs, vec![]).as_node_ref())
        };
        let left = |expire| match end(&[("reason", "402"), ("expire", expire)]) {
            Some(End::Wait(left, _)) => left.as_secs(),
            other => panic!("{other:?}"),
        };
        assert_eq!(left("7200"), 7200);
        assert_eq!(left("0"), 60);
        assert_eq!(left("99999999999"), LONGEST_BAN);
        assert_eq!(left("?"), 3600);
        assert_eq!(end(&[("reason", "401")]), Some(End::Unlinked));
        assert_eq!(end(&[("reason", "503")]), None);
        assert_eq!(end(&[("reason", "405")]), None);
        assert_eq!(end(&[]), None);
        assert_eq!(ending(&node("ib", &[], vec![]).as_node_ref()), None);
    }
    #[test]
    fn a_packet_that_makes_no_sense_is_skipped() {
        let good = wacore_binary::marshal::marshal(&node("ib", &[], vec![])).unwrap();
        let data = open(&good).unwrap();
        let read = wacore_binary::marshal::unmarshal_ref(&data).unwrap();
        assert_eq!(read.tag, "ib");
        for bad in [&[][..], &[0], &[0, 255, 1, 2], &[2, 1, 2, 3], &good[..good.len() - 1]] {
            assert!(open(bad).is_none(), "{bad:?}");
        }
    }
}
