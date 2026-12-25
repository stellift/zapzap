use super::Screen;
use wacore::libsignal::protocol::error::Result;
use zapzap_core::link::{civil_date, clock_at, say};

const SHOWN_CALLS: usize = 20;
const SHOWN_STORIES: usize = 8;
const DAY: i64 = 24 * 60 * 60;
const BRASILIA: i64 = -3 * 60 * 60;

fn now() -> i64 {
    wacore::time::now_secs_u64() as i64
}

fn when(ts: i64) -> String {
    let days = (now() + BRASILIA).div_euclid(DAY) - (ts + BRASILIA).div_euclid(DAY);
    match days {
        0 => clock_at(ts),
        1 => format!("Ontem às {}", clock_at(ts)),
        _ => {
            let (_, month, day) = civil_date(ts + BRASILIA);
            format!("{day:02}/{month:02}")
        }
    }
}

pub struct Story {
    pub id: String,
    pub text: String,
}

impl Screen {
    pub fn log_call(&self, fields: &[String]) -> Result<()> {
        let [line, kind, _, _, name] = fields else { return Ok(()) };
        if line != "NEWCALL" {
            return Ok(());
        }
        let connection = self.database.lock();
        let mut statement = connection.prepare(c"INSERT INTO call_log(kind, ts, name) VALUES(?1, ?2, ?3)")?;
        statement.bind_text(1, kind)?;
        statement.bind_id(2, now().try_into().unwrap_or(u32::MAX))?;
        statement.bind_text(3, name)?;
        statement.step().map(|_| ())
    }

    pub(super) fn calls(&self) -> Result<()> {
        let rows = self.rows(c"SELECT kind || char(31) || ts || char(31) || name FROM call_log ORDER BY rowid DESC LIMIT 20", None)?;
        for row in rows.iter().take(SHOWN_CALLS) {
            let fields: Vec<&str> = row.splitn(3, '\u{1f}').collect();
            let [kind, ts, name] = fields[..] else { continue };
            say(&["CALL", kind, "1", &when(ts.parse().unwrap_or(0)), name]);
        }
        Ok(())
    }

    pub fn stories(&mut self) -> Result<()> {
        let oldest = (now() - DAY).to_string();
        for sql in [c"DELETE FROM media WHERE id IN (SELECT id FROM stories WHERE ts<?1)", c"DELETE FROM stories WHERE ts<?1"] {
            let connection = self.database.lock();
            let mut statement = connection.prepare(sql)?;
            statement.bind_id(1, oldest.parse().unwrap_or(0))?;
            statement.step()?;
        }
        say(&["STORYRESET"]);
        self.tellers.clear();
        if let Some(mine) = self.rows(c"SELECT ts FROM stories WHERE own=1 ORDER BY ts DESC LIMIT 1", None)?.pop() {
            say(&["MYSTORY", &when(mine.parse().unwrap_or(0))]);
        }
        let rows = self.rows(c"SELECT sender || char(31) || count(*) || char(31) || sum(seen=0) || char(31) || max(ts) FROM stories WHERE own=0 GROUP BY sender ORDER BY max(ts) DESC LIMIT 8", None)?;
        for row in rows.iter().take(SHOWN_STORIES) {
            let fields: Vec<&str> = row.splitn(4, '\u{1f}').collect();
            let [sender, count, unseen, ts] = fields[..] else { continue };
            let Ok(jid) = sender.parse() else { continue };
            say(&["STORY", count, unseen, &when(ts.parse().unwrap_or(0)), &self.name_of(&jid)?]);
            self.tellers.push(sender.to_string());
        }
        Ok(())
    }

    pub fn open_story(&mut self, index: usize) -> Result<Option<Story>> {
        let Some(sender) = self.tellers.get(index).cloned() else { return Ok(None) };
        let unseen = self.rows(c"SELECT id FROM stories WHERE own=0 AND sender=?1 AND seen=0 ORDER BY ts LIMIT 1", Some(&sender))?.pop();
        let id = match unseen {
            Some(id) => Some(id),
            None => self.rows(c"SELECT id FROM stories WHERE own=0 AND sender=?1 ORDER BY ts DESC LIMIT 1", Some(&sender))?.pop(),
        };
        let Some(id) = id else { return Ok(None) };
        let text = self.rows(c"SELECT text FROM stories WHERE id=?1", Some(&id))?.pop().unwrap_or_default();
        self.rows(c"UPDATE stories SET seen=1 WHERE id=?1", Some(&id))?;
        self.stories()?;
        Ok(Some(Story { id, text }))
    }
}
