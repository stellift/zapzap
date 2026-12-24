use super::*;
use crate::receive::{forget_content, react, reactions_of, Update, DELETED, ME, SEEN, UNREAD};
use wa::message::protocol_message::Type;
use wacore::iq::privacy::{PrivacyCategory, PrivacySettingsSpec, PrivacyValue};
use wacore::proto_helpers::{build_quote_context_with_info, build_reaction_message, MessageExt};
use wacore_binary::builder::NodeBuilder;

const QUOTED_TEXT: usize = 200;
const IDS_PER_RECEIPT: u32 = 256;
const RECEIPTS_AT_ONCE: usize = 4;
const TO_TELL: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Edit,
    Delete,
    React,
}

struct Known {
    sender: Jid,
    from_me: bool,
    text: String,
}

fn known(database: &Database, chat: &Jid, id: &str) -> Result<Option<Known>> {
    let key = chat.to_string();
    let row = texts(
        database,
        c"SELECT from_me || char(31) || sender || char(31) || text FROM messages WHERE chat=?1 AND id=?2",
        &[Text(&key), Text(id)],
    )?
    .pop();
    Ok(row.and_then(|row| {
        let mut fields = row.splitn(3, '\u{1f}');
        Some(Known {
            from_me: fields.next()? == "1",
            sender: fields.next()?.parse().ok()?,
            text: fields.next()?.into(),
        })
    }))
}

fn state_of(database: &Database, id: &str) -> Result<Option<i64>> {
    number(
        database,
        c"SELECT state FROM sent_messages WHERE id=?1",
        &[Text(id)],
    )
}

pub(crate) fn wire_person(
    database: &Database,
    device: &Device,
    lid: bool,
    person: &Jid,
) -> Result<Jid> {
    if is_own(device, person) {
        return Ok(own_address(device, lid).to_non_ad());
    }
    let resolved = resolve(database, &person.to_non_ad())?;
    if lid {
        return Ok(resolved);
    }
    Ok(phone_of(database, &resolved)?.map_or(resolved, Jid::pn))
}

pub(super) fn localize(
    message: &mut wa::Message,
    database: &Database,
    device: &Device,
    chat: &Jid,
    group: Option<AddressingMode>,
) -> Result<()> {
    let (wire, lid) = match group {
        Some(mode) => (chat.clone(), mode == AddressingMode::Lid),
        None => (
            wire_chat(database, device, chat)?,
            device.lid_migrated && device.lid.is_some(),
        ),
    };
    let person = |text: &mut Option<String>| -> Result<()> {
        if let Some(jid) = text.as_deref().and_then(|text| text.parse::<Jid>().ok()) {
            *text = Some(wire_person(database, device, lid, &jid)?.to_string());
        }
        Ok(())
    };
    let keys = [
        message
            .reaction_message
            .as_option_mut()
            .and_then(|reaction| reaction.key.as_option_mut()),
        message
            .protocol_message
            .as_option_mut()
            .and_then(|protocol| protocol.key.as_option_mut()),
    ];
    for key in keys.into_iter().flatten() {
        key.remote_jid = Some(wire.to_string());
        person(&mut key.participant)?;
    }
    if let Some(context) = message
        .extended_text_message
        .as_option_mut()
        .and_then(|text| text.context_info.as_option_mut())
    {
        person(&mut context.participant)?;
    }
    Ok(())
}

fn action_of(message: &wa::Message) -> Option<(Action, String)> {
    let (action, key) = if let Some(reaction) = message.reaction_message.as_option() {
        (Action::React, reaction.key.as_option()?)
    } else {
        let protocol = message.protocol_message.as_option()?;
        let action = match protocol.edited_message.is_set() {
            true => Action::Edit,
            false => Action::Delete,
        };
        (action, protocol.key.as_option()?)
    };
    Some((action, key.id.clone()?))
}

fn stored_action(database: &Database, id: &str) -> Result<Option<(wa::Message, Action, String)>> {
    let bytes = stored_message(database, id)?;
    let Ok(message) = waproto::codec::message_decode(&bytes) else {
        return Ok(None);
    };
    Ok(action_of(&message).map(|(action, target)| (message, action, target)))
}

pub(super) fn is_action(database: &Database, id: &str) -> Result<bool> {
    Ok(stored_action(database, id)?.is_some())
}

pub(super) fn settle(
    database: &Database,
    chat: &Jid,
    id: &str,
    accepted: bool,
    output: &mut Output,
) -> Result<bool> {
    let Some((message, action, target)) = stored_action(database, id)? else {
        return Ok(false);
    };
    let key = chat.to_string();
    if !accepted {
        let restored = match action {
            Action::Edit => known(database, chat, &target)?.map(|known| Update::Edited {
                chat: chat.clone(),
                id: target.clone(),
                text: known.text,
            }),
            Action::Delete => None,
            Action::React => {
                let (mine, counts) = reactions_of(database, chat, &target)?;
                Some(Update::Reacted {
                    chat: chat.clone(),
                    id: target.clone(),
                    mine,
                    counts,
                })
            }
        };
        output.events.extend(restored.map(Event::Screen));
        output.events.push(Event::Refused {
            chat: chat.clone(),
            id: target,
            action,
        });
        return Ok(true);
    }
    let update = match action {
        Action::Edit => {
            let protocol = message.protocol_message.as_option();
            let text = protocol
                .and_then(|protocol| protocol.edited_message.as_option())
                .and_then(|edited| edited.text_content())
                .unwrap_or_default();
            run(
                database,
                c"UPDATE messages SET text=?3 WHERE chat=?1 AND id=?2 AND from_me=1",
                &[Text(&key), Text(&target), Text(text)],
            )?
            .then(|| Update::Edited {
                chat: chat.clone(),
                id: target.clone(),
                text: text.into(),
            })
        }
        Action::Delete => remove(database, chat, &target, true)?,
        Action::React => {
            let reaction = message.reaction_message.as_option();
            let emoji = reaction.and_then(|reaction| reaction.text.as_deref());
            let ts = reaction
                .and_then(|reaction| reaction.sender_timestamp_ms)
                .unwrap_or_default();
            react(
                database,
                chat,
                &target,
                ME,
                emoji.unwrap_or_default(),
                ts / 1000,
            )?
        }
    };
    output.events.extend(update.map(Event::Screen));
    Ok(true)
}

fn remove(database: &Database, chat: &Jid, id: &str, sent: bool) -> Result<Option<Update>> {
    let key = chat.to_string();
    let removed = match sent {
        true => run(
            database,
            c"UPDATE messages SET text=?3, reply='' WHERE chat=?1 AND id=?2 AND from_me=1 AND text<>?3",
            &[Text(&key), Text(id), Text(DELETED)],
        )?,
        false => run(
            database,
            c"DELETE FROM messages WHERE chat=?1 AND id=?2 AND from_me=1",
            &[Text(&key), Text(id)],
        )?,
    };
    forget_content(database, chat, id)?;
    run(
        database,
        c"DELETE FROM sent_messages WHERE id=?1",
        &[Text(id)],
    )?;
    Ok(removed.then(|| Update::Revoked {
        chat: chat.clone(),
        id: id.into(),
        from_me: true,
    }))
}

pub(super) fn seen_elsewhere(
    database: &Database,
    chat: &Jid,
    id: &str,
    output: &mut Output,
) -> Result<()> {
    let key = chat.to_string();
    if run(
        database,
        c"UPDATE messages SET read=1 WHERE chat=?1 AND read<>1 AND ts<=(SELECT max(ts) FROM messages WHERE chat=?1 AND id=?2)",
        &[Text(&key), Text(id)],
    )? {
        output
            .events
            .push(Event::Screen(Update::Seen { chat: chat.clone() }));
    }
    Ok(())
}

impl Outbox {
    pub fn reply(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
        text: &str,
    ) -> Result<(String, Output)> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let Some(found) = known(database, &chat, id)? else {
            return self.send(signal, device, &chat, text);
        };
        let quoted = wa::Message {
            conversation: Some(found.text.chars().take(QUOTED_TEXT).collect()),
            ..Default::default()
        };
        let context = build_quote_context_with_info(id, &found.sender, &chat, &chat, &quoted);
        let message = wa::Message {
            extended_text_message: Some(wa::message::ExtendedTextMessage {
                text: Some(text.into()),
                context_info: Some(context).into(),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        self.queue(signal, device, &chat, &message, Some((text, id)))
    }

    pub fn edit(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
        text: &str,
    ) -> Result<Output> {
        let content = wa::Message {
            conversation: Some(text.into()),
            ..Default::default()
        };
        self.change(signal, device, chat, id, Some(content))
    }

    pub fn delete(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
    ) -> Result<Output> {
        self.change(signal, device, chat, id, None)
    }

    fn change(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
        content: Option<wa::Message>,
    ) -> Result<Output> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let action = match content {
            Some(_) => Action::Edit,
            None => Action::Delete,
        };
        let failed = state_of(database, id)? == Some(FAILED.into());
        let found =
            known(database, &chat, id)?.filter(|found| found.from_me && found.text != DELETED);
        let empty = content
            .as_ref()
            .is_some_and(|content| content.conversation.as_deref() == Some(""));
        let mut output = Output::default();
        if failed && action == Action::Delete {
            let removed = remove(database, &chat, id, false)?;
            output.events.extend(removed.map(Event::Screen));
            return Ok(output);
        }
        let Some(found) = found.filter(|_| !failed && !empty) else {
            output.events.push(Event::Refused {
                chat,
                id: id.into(),
                action,
            });
            return Ok(output);
        };
        let edited = action == Action::Edit;
        let message = wa::Message {
            protocol_message: Some(wa::message::ProtocolMessage {
                key: Some(wa::MessageKey {
                    remote_jid: Some(chat.to_string()),
                    from_me: Some(true),
                    id: Some(id.into()),
                    participant: (edited && chat.is_group()).then(|| found.sender.to_string()),
                })
                .into(),
                r#type: Some(if edited {
                    Type::MessageEdit
                } else {
                    Type::Revoke
                }),
                edited_message: content.into(),
                timestamp_ms: edited.then(wacore::time::now_millis),
                ..Default::default()
            })
            .into(),
            ..Default::default()
        };
        Ok(self.queue(signal, device, &chat, &message, None)?.1)
    }

    pub fn react(
        &mut self,
        signal: &SignalStore,
        device: &Device,
        chat: &Jid,
        id: &str,
        emoji: &str,
    ) -> Result<Output> {
        let database = signal.database();
        let chat = canonical(database, chat)?;
        let Some(found) = known(database, &chat, id)? else {
            let mut output = Output::default();
            output.events.push(Event::Refused {
                chat,
                id: id.into(),
                action: Action::React,
            });
            return Ok(output);
        };
        let key = wa::MessageKey {
            remote_jid: Some(chat.to_string()),
            from_me: Some(found.from_me),
            id: Some(id.into()),
            participant: (chat.is_group() && !found.from_me).then(|| found.sender.to_string()),
        };
        let message = build_reaction_message(key, emoji, wacore::time::now_millis());
        Ok(self.queue(signal, device, &chat, &message, None)?.1)
    }

    pub fn read(&mut self, signal: &SignalStore, device: &Device, chat: &Jid) -> Result<Output> {
        let database = signal.database();
        let key = canonical(database, chat)?.to_string();
        let mut output = Output::default();
        if run(
            database,
            c"UPDATE messages SET read=?2 WHERE chat=?1 AND read=?3 AND from_me=0",
            &[Text(&key), Number(TO_TELL), Number(UNREAD)],
        )? {
            self.reading = true;
            self.tell_read(database, device, &mut output)?;
        }
        Ok(output)
    }

    pub(super) fn ask_privacy(&mut self, output: &mut Output) {
        let node = RequestUtils::new(String::new())
            .build_iq_node(PrivacySettingsSpec.build_iq(), Some(PRIVACY_QUERY.into()));
        output.nodes.push(node);
    }

    pub(super) fn learn_privacy(&mut self, node: &NodeRef<'_>) {
        let good = attribute(node, "type").as_deref() == Some("result");
        match PrivacySettingsSpec.parse_response(node) {
            Ok(settings) if good => {
                let value = settings.get_value(&PrivacyCategory::ReadReceipts);
                self.receipts_hidden = Some(value == Some(&PrivacyValue::None));
            }
            _ => eprintln!("cannot read the privacy settings"),
        }
    }

    pub(super) fn tell_read(
        &mut self,
        database: &Database,
        device: &Device,
        output: &mut Output,
    ) -> Result<()> {
        let Some(hidden) = self.receipts_hidden else {
            return Ok(());
        };
        if !self.online || !self.reading {
            return Ok(());
        }
        for _ in 0..RECEIPTS_AT_ONCE {
            let next = texts(
                database,
                c"SELECT chat || char(31) || sender FROM messages WHERE read=2 LIMIT 1",
                &[],
            )?
            .pop();
            let Some((chat, sender)) = next.as_deref().and_then(|row| row.split_once('\u{1f}'))
            else {
                self.reading = false;
                return Ok(());
            };
            let ids = texts(
                database,
                c"SELECT id FROM messages WHERE chat=?1 AND sender=?2 AND read=2 LIMIT ?3",
                &[Text(chat), Text(sender), Number(IDS_PER_RECEIPT)],
            )?;
            if let (Ok(to), Ok(from)) = (chat.parse::<Jid>(), sender.parse::<Jid>()) {
                output
                    .nodes
                    .push(read_receipt(database, device, &to, &from, &ids, hidden)?);
            }
            database.transaction(|| {
                for id in &ids {
                    run(
                        database,
                        c"UPDATE messages SET read=?4 WHERE chat=?1 AND id=?2 AND sender=?3",
                        &[Text(chat), Text(id), Text(sender), Number(SEEN)],
                    )?;
                }
                Ok::<_, SignalProtocolError>(())
            })?;
        }
        Ok(())
    }
}

fn read_receipt(
    database: &Database,
    device: &Device,
    chat: &Jid,
    sender: &Jid,
    ids: &[String],
    hidden: bool,
) -> Result<Node> {
    let group = chat.is_group();
    let to = match group {
        true => chat.clone(),
        false => wire_chat(database, device, chat)?,
    };
    let kind = if hidden && !group {
        "read-self"
    } else {
        "read"
    };
    let mut builder = NodeBuilder::new("receipt")
        .attr("to", &to)
        .attr("type", kind)
        .attr("id", ids[0].as_str())
        .attr("t", now().to_string());
    if group {
        let mode = number(
            database,
            c"SELECT lid FROM group_modes WHERE chat=?1",
            &[Text(&chat.to_string())],
        )?;
        let sender = wire_person(database, device, mode != Some(0), sender)?;
        builder = builder.attr("participant", &sender);
    }
    if ids.len() > 1 {
        let items = ids[1..]
            .iter()
            .map(|id| NodeBuilder::new("item").attr("id", id.as_str()).build());
        let list = NodeBuilder::new("list").children(items.collect::<Vec<_>>());
        builder = builder.children([list.build()]);
    }
    Ok(builder.build())
}
