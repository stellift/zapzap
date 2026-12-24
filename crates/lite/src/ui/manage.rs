use super::{Screen, MAX_CHATS};
use crate::appstate::{self, Event};
use crate::history;
use crate::older::Wanted;
use std::process::{Command, Stdio};
use wacore::libsignal::protocol::error::Result;
use wacore_binary::Jid;
use zapzap_core::contacts::ContactBook;
use zapzap_core::link::{clock_at, contacts_reply, say, stamp_at};

const UI_CONTACTS: usize = 40;

impl Screen {
    pub fn older(&self, chat: usize, anchor: &str) -> Result<bool> {
        let number = chat.to_string();
        let Some(jid) = self.chats.get(chat) else { return Ok(false) };
        let key = jid.to_string();
        let page = self.older_rows(&key, anchor)?;
        self.past(&number, &key, &page)?;
        if !page.is_empty() {
            say(&["PASTEND", &number, "1"]);
        }
        Ok(!page.is_empty())
    }

    fn past(&self, number: &str, key: &str, page: &[String]) -> Result<()> {
        for row in page {
            let fields: Vec<&str> = row.splitn(6, '\u{1f}').collect();
            let [sender, id, ts, from_me, reply, text] = fields[..] else { continue };
            self.line("PAST", number, from_me, ts.parse().unwrap_or(0), id, reply, text)?;
            if from_me == "0" && key.ends_with("@g.us") {
                if let Ok(sender) = sender.parse::<Jid>() {
                    say(&["WHO", number, id, &self.name_of(&sender)?]);
                }
            }
        }
        Ok(())
    }

    pub fn no_older(&self, chat: usize) {
        say(&["PASTEND", &chat.to_string(), "0"]);
    }

    pub fn older_arrived(&self, wanted: &Wanted) -> Result<()> {
        if let Some(chat) = self.chats.iter().position(|known| *known == wanted.chat) {
            if !self.older(chat, &wanted.anchor)? {
                self.no_older(chat);
            }
        }
        Ok(())
    }

    fn older_rows(&self, chat: &str, anchor: &str) -> Result<Vec<String>> {
        let connection = self.database.lock();
        let mut statement = connection.prepare(c"SELECT m.sender || char(31) || m.id || char(31) || m.ts || char(31) || m.from_me || char(31) || m.reply || char(31) || m.text FROM messages m, (SELECT ts, id FROM messages WHERE chat=?1 AND id=?2 LIMIT 1) a WHERE m.chat=?1 AND (m.ts<a.ts OR (m.ts=a.ts AND m.id<a.id)) ORDER BY m.ts DESC, m.id DESC LIMIT 16")?;
        statement.bind_text(1, chat)?;
        statement.bind_text(2, anchor)?;
        let mut rows = Vec::new();
        while statement.step()? {
            rows.push(String::from_utf8_lossy(statement.blob()).into_owned());
        }
        Ok(rows)
    }

    fn book(&self) -> Result<ContactBook> {
        let mut book = ContactBook::new();
        for row in self.rows(c"SELECT jid || char(31) || name FROM names ORDER BY rank DESC", None)? {
            if let Some((jid, name)) = row.split_once('\u{1f}') {
                book.insert_with_id(name, Some(jid));
            }
        }
        Ok(book)
    }

    pub fn contacts(&self, query: &str) -> Result<()> {
        let book = self.book()?;
        for line in contacts_reply(&book.search(query, UI_CONTACTS)) {
            say(&line.iter().map(String::as_str).collect::<Vec<_>>());
        }
        Ok(())
    }

    pub fn open_chat(&mut self, name: &str, own: Option<&Jid>) -> Result<()> {
        let jid = if name.is_empty() { own.map(Jid::to_non_ad) } else { self.find(name)? };
        let Some(jid) = jid else {
            say(&["STATUS", "Não foi possível abrir a conversa."]);
            return Ok(());
        };
        if name.is_empty() {
            let own = crate::receive::resolve(&self.database, &jid)?;
            history::remember(&self.database, &own, "Você", history::SAVED)?;
        }
        self.open_person(&jid)
    }

    pub fn open_person(&mut self, jid: &Jid) -> Result<()> {
        let jid = crate::receive::resolve(&self.database, jid)?;
        let known = self.chats.contains(&jid);
        let index = self.add(&jid, "")?;
        if known {
            self.restore(index)?;
        }
        say(&["SHOWCHAT", &index.to_string()]);
        Ok(())
    }

    fn find(&self, name: &str) -> Result<Option<Jid>> {
        if name.len() >= 8 && name.bytes().all(|byte| byte.is_ascii_digit()) {
            return Ok(Some(Jid::pn(name)));
        }
        Ok(self.book()?.id_of(name).and_then(|id| id.parse().ok()))
    }

    pub fn contact_named(&self, name: &str) -> Result<Option<(Jid, String)>> {
        let mut namesakes = 0;
        for jid in &self.chats {
            namesakes += u32::from(self.name_of(jid)? == name);
        }
        if namesakes > 1 {
            return Ok(None);
        }
        Ok(self.find(name)?.map(|jid| (jid, name.to_string())))
    }

    pub fn contact_at(&self, chat: usize) -> Result<Option<(Jid, String)>> {
        let Some(jid) = self.chats.get(chat) else { return Ok(None) };
        Ok(Some((jid.clone(), self.name_of(jid)?)))
    }

    pub fn view(&mut self, chat: usize) {
        self.viewing = Some(chat);
    }

    pub(super) fn quietest(&self) -> Result<usize> {
        let mut found = (true, i64::MAX, 0);
        for (index, jid) in self.chats.iter().enumerate() {
            if self.viewing == Some(index) {
                continue;
            }
            let last = self.rows(c"SELECT ts FROM messages WHERE chat=?1 ORDER BY ts DESC LIMIT 1", Some(&jid.to_string()))?.pop();
            let last = last.and_then(|ts| ts.parse().ok()).unwrap_or(0);
            found = found.min((!self.removed.contains(&index), last, index));
        }
        Ok(found.2)
    }

    pub(super) fn restore(&mut self, index: usize) -> Result<()> {
        if let Some(place) = self.removed.iter().position(|&gone| gone == index) {
            self.removed.remove(place);
            let jid = self.chats[index].clone();
            say(&["CHAT", &index.to_string(), "0", "", &self.name_of(&jid)?, ""]);
        }
        Ok(())
    }

    fn gone(&mut self, jid: &Jid) {
        let Some(index) = self.chats.iter().position(|known| known == jid) else { return };
        if !self.removed.contains(&index) {
            self.removed.push(index);
        }
        say(&["GONE", &index.to_string()]);
    }

    fn redraw(&mut self, jid: &Jid) -> Result<()> {
        let known = self.chats.iter().position(|known| known == jid);
        if known.is_none() && self.chats.len() >= MAX_CHATS {
            return Ok(());
        }
        let index = known.map_or_else(|| self.add(jid, ""), Ok)?;
        self.removed.retain(|&gone| gone != index);
        let (number, key) = (index.to_string(), jid.to_string());
        say(&["FORGET", &number]);
        self.refresh(jid)?;
        if appstate::muted(&self.database, jid)? {
            say(&["MUTED", &number, "1"]);
        }
        let page = self.rows(c"SELECT sender || char(31) || id || char(31) || ts || char(31) || from_me || char(31) || reply || char(31) || text FROM messages WHERE chat=?1 ORDER BY ts DESC, id DESC LIMIT 8", Some(&key))?;
        self.past(&number, &key, &page)
    }

    pub fn notify(&self, chat: usize) -> Result<()> {
        let Some(jid) = self.chats.get(chat) else { return Ok(()) };
        if appstate::muted(&self.database, jid)? {
            return Ok(());
        }
        let last = self.rows(c"SELECT text FROM messages WHERE chat=?1 AND from_me=0 ORDER BY ts DESC, id DESC LIMIT 1", Some(&jid.to_string()))?.pop();
        let Some(text) = last else { return Ok(()) };
        let body = text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let _ = Command::new("notify-send")
            .args(["--app-name=ZapZap", "--", self.name_of(jid)?.as_str(), body.as_str()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn();
        Ok(())
    }

    pub fn follow(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Loaded => self.load()?,
            Event::Named(chat) | Event::Read(chat) => self.refresh(&chat)?,
            Event::Redraw(chat) => self.redraw(&chat)?,
            Event::Gone(chat) => self.gone(&chat),
            Event::Starred { chat, id, starred } => {
                if let Some(index) = self.chats.iter().position(|known| *known == chat) {
                    say(&["STARRED", &index.to_string(), &id, if starred { "1" } else { "0" }]);
                }
            }
            Event::Muted { chat, muted } => {
                if let Some(index) = self.chats.iter().position(|known| *known == chat) {
                    say(&["MUTED", &index.to_string(), if muted { "1" } else { "0" }]);
                }
            }
        }
        Ok(())
    }

    pub(super) fn last_time(&self, chat: &Jid) -> Result<String> {
        let last = self.rows(c"SELECT max(ts) FROM messages WHERE chat=?1", Some(&chat.to_string()))?.pop();
        Ok(clock_at(last.and_then(|ts| ts.parse().ok()).unwrap_or(0)))
    }

    pub(super) fn line(&self, kind: &str, index: &str, from_me: &str, ts: i64, id: &str, reply: &str, text: &str) -> Result<()> {
        let media = crate::media::of(&self.database, id)?;
        let text = media.as_ref().map_or(text, |media| &media.caption);
        say(&[kind, index, from_me, "0", &stamp_at(ts), id, reply, text]);
        if appstate::starred(&self.database, id)? {
            say(&["STARRED", index, id, "1"]);
        }
        if let Some(media) = media {
            say(&["MEDIA", index, id, &media.kind.to_string(), &media.width.to_string(), &media.height.to_string(), &media.label]);
        }
        let Some(jid) = index.parse::<usize>().ok().and_then(|index| self.chats.get(index)) else { return Ok(()) };
        let (mine, counts) = crate::receive::reactions_of(&self.database, jid, id)?;
        if !counts.is_empty() {
            say(&["REACTIONS", index, id, &mine, &counts]);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::send::tests::{Side, ME, ME_LID};
    use crate::send::Value::{Number, Text};
    use crate::signal_store::Database;

    fn person(number: usize) -> Jid {
        Jid::pn(format!("55119000{number:05}"))
    }

    fn write(database: &Database, chat: &Jid, ts: u32) {
        let sql = c"INSERT INTO messages(chat, sender, id, ts, from_me, text) VALUES(?1, ?1, ?2, ?3, 0, 'oi')";
        crate::send::run(database, sql, &[Text(&chat.to_string()), Text(&format!("M{ts}")), Number(ts)]).unwrap();
    }

    #[test]
    fn a_new_conversation_takes_the_place_of_the_quietest() {
        let me = Side::new(ME, ME_LID, 7);
        let database = me.signal.database();
        history::create_tables(database).unwrap();
        appstate::create_tables(database).unwrap();
        let mut screen = Screen::new(database).unwrap();
        for number in 0..MAX_CHATS {
            write(database, &person(number), 100 + number as u32);
            assert_eq!(screen.add(&person(number), "").unwrap(), number);
        }
        screen.view(0);
        assert_eq!(screen.add(&person(5), "").unwrap(), 5);
        write(database, &person(100), 900);
        assert_eq!(screen.add(&person(100), "").unwrap(), 1);
        assert_eq!(screen.chat(1), Some(person(100)));
        screen.gone(&person(30));
        assert_eq!(screen.add(&person(101), "").unwrap(), 30);
        assert!(screen.removed.is_empty());
        screen.view(30);
        assert_eq!(screen.add(&person(102), "").unwrap(), 0);
        assert_eq!(screen.chats.len(), MAX_CHATS);
    }
}
