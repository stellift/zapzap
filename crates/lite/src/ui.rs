use crate::media;
use crate::receive::{self, Incoming, Update};
use crate::send::Progress;
use crate::signal_store::Database;
use std::ffi::CStr;
use wacore::libsignal::protocol::error::Result;
use wacore_binary::Jid;
use zapzap_core::link::{clock_at, say, stamp_at};

const SHOWN_CHATS: usize = 40;
const MAX_CHATS: usize = 48;
const SHOWN_MESSAGES: usize = 8;

pub struct Screen {
    database: Database,
    chats: Vec<Jid>,
}

impl Screen {
    pub fn new(database: &Database) -> Result<Self> {
        database.lock().execute(c"CREATE TABLE IF NOT EXISTS names(jid TEXT PRIMARY KEY NOT NULL, name TEXT NOT NULL) WITHOUT ROWID")?;
        Ok(Screen { database: database.clone(), chats: Vec::new() })
    }

    fn rows(&self, sql: &CStr, key: Option<&str>) -> Result<Vec<String>> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(sql)?;
        if let Some(key) = key {
            statement.bind_text(1, key)?;
        }
        let mut rows = Vec::new();
        while statement.step()? {
            rows.push(String::from_utf8_lossy(statement.blob()).into_owned());
        }
        Ok(rows)
    }

    fn name_of(&self, jid: &Jid) -> Result<String> {
        if let Some(name) = self.rows(c"SELECT name FROM names WHERE jid=?1", Some(&jid.to_string()))?.pop() {
            return Ok(name);
        }
        if jid.to_string().ends_with("@g.us") {
            return Ok("Grupo".into());
        }
        Ok(receive::phone_of(&self.database, jid)?.map_or_else(|| jid.user.to_string(), |phone| format!("+{phone}")))
    }

    fn remember(&self, jid: &Jid, name: &str) -> Result<()> {
        let key = jid.to_string();
        let connection = self.database.lock();
        let mut statement = connection.prepare(c"INSERT OR REPLACE INTO names(jid, name) VALUES(?1, ?2)")?;
        statement.bind_text(1, &key)?;
        statement.bind_text(2, name)?;
        statement.step().map(|_| ())
    }

    fn add(&mut self, jid: &Jid, time: &str) -> Result<usize> {
        if let Some(index) = self.chats.iter().position(|known| known == jid) {
            return Ok(index);
        }
        self.chats.push(jid.clone());
        let index = self.chats.len() - 1;
        say(&["CHAT", &index.to_string(), "0", time, &self.name_of(jid)?, ""]);
        Ok(index)
    }

    pub fn load(&mut self) -> Result<()> {
        say(&["RESET"]);
        self.chats.clear();
        let recent = self.rows(c"SELECT chat || char(31) || max(ts) FROM messages GROUP BY chat ORDER BY max(ts) DESC LIMIT 40", None)?;
        for row in recent.iter().take(SHOWN_CHATS) {
            let Some((chat, ts)) = row.split_once('\u{1f}') else { continue };
            let Ok(jid) = chat.parse::<Jid>() else { continue };
            let index = self.add(&jid, &clock_at(ts.parse().unwrap_or(0)))?.to_string();
            let messages = self.rows(c"SELECT sender || char(31) || id || char(31) || ts || char(31) || from_me || char(31) || reply || char(31) || text FROM messages WHERE chat=?1 ORDER BY ts DESC LIMIT 8", Some(chat))?;
            for message in messages.iter().take(SHOWN_MESSAGES).rev() {
                let fields: Vec<&str> = message.splitn(6, '\u{1f}').collect();
                let [sender, id, ts, from_me, reply, text] = fields[..] else { continue };
                self.message(&index, from_me, ts.parse().unwrap_or(0), id, reply, text)?;
                let (mine, counts) = receive::reactions_of(&self.database, &jid, id)?;
                if !counts.is_empty() {
                    say(&["REACTIONS", &index, id, &mine, &counts]);
                }
                if from_me == "0" && chat.ends_with("@g.us") {
                    if let Ok(sender) = sender.parse::<Jid>() {
                        say(&["WHO", &index, id, &self.name_of(&sender)?]);
                    }
                }
            }
            self.count(&jid, &clock_at(ts.parse().unwrap_or(0)))?;
        }
        say(&["OPEN"]);
        Ok(())
    }

    fn message(&self, index: &str, from_me: &str, ts: i64, id: &str, reply: &str, text: &str) -> Result<()> {
        let media = media::of(&self.database, id)?;
        let text = media.as_ref().map_or(text, |media| &media.caption);
        say(&["MSG", index, from_me, "0", &stamp_at(ts), id, reply, text]);
        if let Some(media) = media {
            say(&["MEDIA", index, id, &media.kind.to_string(), &media.width.to_string(), &media.height.to_string(), &media.label]);
        }
        Ok(())
    }

    pub fn thumbnail(&self, chat: usize, id: &str) -> Result<()> {
        let number = chat.to_string();
        let Some((width, height, pixels)) = media::thumbnail(&self.database, id)? else {
            say(&["THUMBFAIL", &number, id]);
            return Ok(());
        };
        say(&["THUMB", &number, id, &width.to_string(), &height.to_string()]);
        for (row, bytes) in pixels.chunks(width * 2).enumerate() {
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            say(&["THUMBROW", &number, id, &row.to_string(), &hex]);
        }
        Ok(())
    }

    fn count(&self, jid: &Jid, time: &str) -> Result<()> {
        let Some(index) = self.chats.iter().position(|known| known == jid) else { return Ok(()) };
        let unread = receive::unread(&self.database, jid)?.min(255);
        say(&["CHAT", &index.to_string(), &unread.to_string(), time, &self.name_of(jid)?, ""]);
        Ok(())
    }

    pub fn chat(&self, index: usize) -> Option<Jid> {
        self.chats.get(index).cloned()
    }

    pub fn presence(&self, from: &Jid, text: &str) -> Result<()> {
        let from = receive::resolve(&self.database, &from.to_non_ad())?;
        for (index, chat) in self.chats.iter().enumerate() {
            if receive::resolve(&self.database, chat)? == from {
                say(&["PRESENCE", &index.to_string(), text]);
            }
        }
        Ok(())
    }

    pub fn progress(&self, chat: &Jid, progress: Progress) {
        let Some(index) = self.chats.iter().position(|known| known == chat) else { return };
        let line = match progress {
            Progress::Sent => return,
            Progress::Delivered => "DELIVERED",
            Progress::Read => "READ",
            Progress::Failed(code) => {
                eprintln!("a message was not sent: {code:?}");
                "SENDFAIL"
            }
        };
        say(&[line, &index.to_string()]);
    }

    pub fn apply(&mut self, update: Update) -> Result<()> {
        match update {
            Update::Message(message) => self.show(message)?,
            Update::Edited { chat, id, text } => {
                if let Some(index) = self.chats.iter().position(|known| *known == chat) {
                    say(&["EDITED", &index.to_string(), &id, &text]);
                }
            }
            Update::Revoked { chat, id, from_me } => {
                if let Some(index) = self.chats.iter().position(|known| *known == chat) {
                    say(&["REVOKED", &index.to_string(), &id, if from_me { "1" } else { "0" }]);
                }
            }
            Update::Reacted { chat, id, mine, counts } => {
                if let Some(index) = self.chats.iter().position(|known| *known == chat) {
                    say(&["REACTIONS", &index.to_string(), &id, &mine, &counts]);
                }
            }
            Update::Seen { chat } => {
                let last = self.rows(c"SELECT max(ts) FROM messages WHERE chat=?1", Some(&chat.to_string()))?.pop();
                self.count(&chat, &clock_at(last.and_then(|ts| ts.parse().ok()).unwrap_or(0)))?;
            }
            Update::Moved { .. } => self.load()?,
        }
        Ok(())
    }

    fn show(&mut self, message: Incoming) -> Result<()> {
        if !message.from_me && !message.push_name.is_empty() {
            self.remember(&message.sender, &message.push_name)?;
            if !message.is_group {
                self.remember(&message.chat, &message.push_name)?;
            }
        }
        if !self.chats.contains(&message.chat) && self.chats.len() >= MAX_CHATS {
            return self.load();
        }
        let index = self.add(&message.chat, &clock_at(message.ts))?.to_string();
        self.message(&index, if message.from_me { "1" } else { "0" }, message.ts, &message.id, &message.reply, &message.text)?;
        if message.is_group && !message.from_me {
            say(&["WHO", &index, &message.id, &self.name_of(&message.sender)?]);
        }
        Ok(())
    }
}
