use wacore_binary::builder::NodeBuilder;
use wacore_binary::{Jid, Node, NodeRef};
use zapzap_core::link::last_seen_text;

pub fn available(name: &str) -> Node {
    let mut builder = NodeBuilder::new("presence").attr("type", "available");
    if !name.is_empty() {
        builder = builder.attr("name", name.to_string());
    }
    builder.build()
}

pub fn subscribe(chat: &Jid) -> Node {
    NodeBuilder::new("presence").attr("type", "subscribe").attr("to", chat).build()
}

pub fn incoming(node: &NodeRef<'_>, now: i64) -> Option<(Jid, String)> {
    let from = node.attrs().optional_jid("from")?;
    let attribute = |key: &str| node.get_attr(key).map(|value| value.as_str().into_owned());
    let text = match node.tag.as_ref() {
        "chatstate" => {
            if from.to_string().ends_with("@g.us") {
                return None;
            }
            match node.get_optional_child("composing") {
                Some(composing) if composing.get_attr("media").is_some_and(|media| media.as_str() == "audio") => "gravando áudio…".into(),
                Some(_) => "digitando…".into(),
                None => String::new(),
            }
        }
        "presence" if attribute("type").as_deref() == Some("unavailable") => attribute("last")
            .and_then(|last| last.parse().ok())
            .map_or_else(String::new, |seen| last_seen_text(now, seen)),
        "presence" => "online".into(),
        _ => return None,
    };
    Some((from, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(node: Node) -> Option<String> {
        incoming(&node.as_node_ref(), 1_700_000_000).map(|(_, text)| text)
    }

    fn from(tag: &'static str) -> NodeBuilder {
        NodeBuilder::new(tag).attr("from", "5511900000002@s.whatsapp.net")
    }

    #[test]
    fn presence_and_typing_become_the_status_line() {
        assert_eq!(read(from("presence").build()).unwrap(), "online");
        assert_eq!(read(from("presence").attr("type", "unavailable").attr("last", "deny").build()).unwrap(), "");
        let seen = from("presence").attr("type", "unavailable").attr("last", "1700000000").build();
        assert!(read(seen).unwrap().starts_with("visto por último hoje às "));
        let typing = from("chatstate").children([NodeBuilder::new("composing").build()]).build();
        assert_eq!(read(typing).unwrap(), "digitando…");
        let voice = from("chatstate").children([NodeBuilder::new("composing").attr("media", "audio").build()]).build();
        assert_eq!(read(voice).unwrap(), "gravando áudio…");
        let stopped = from("chatstate").children([NodeBuilder::new("paused").build()]).build();
        assert_eq!(read(stopped).unwrap(), "");
    }

    #[test]
    fn typing_in_a_group_has_no_line() {
        let node = NodeBuilder::new("chatstate").attr("from", "120363000000000001@g.us").build();
        assert_eq!(read(node), None);
    }
}
