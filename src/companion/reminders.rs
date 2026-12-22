//! Calendar dates, reminders with notes, and the small text boxes they are typed into.
//! No Windows calls. Reminders are kept in `%APPDATA%\RustTM\reminders.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Most characters in a reminder's title and note.
pub const MAX_TITLE: usize = 100;
pub const MAX_NOTE: usize = 1000;
const MAX_REMINDERS: usize = 1000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Date {
    pub y: i32,
    pub m: u8,
    pub d: u8,
}

pub const MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

pub fn days_in(y: i32, m: u8) -> u8 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

impl Date {
    /// 0 = Sunday.
    pub fn weekday(self) -> u8 {
        const T: [i32; 12] = [0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4];
        let y = if self.m < 3 { self.y - 1 } else { self.y };
        (y + y / 4 - y / 100 + y / 400 + T[(self.m.clamp(1, 12) - 1) as usize] + self.d as i32).rem_euclid(7) as u8
    }

    /// The same day `n` months on (or the last day of a shorter month).
    pub fn add_months(self, n: i32) -> Self {
        let t = self.y * 12 + self.m as i32 - 1 + n;
        let (y, m) = (t.div_euclid(12).clamp(1970, 9999), (t.rem_euclid(12) + 1) as u8);
        Self { y, m, d: self.d.min(days_in(y, m)) }
    }

    /// 22/12/2026, or 12/22/2026 with the month first.
    pub fn text(self, month_first: bool) -> String {
        let (a, b) = if month_first { (self.m, self.d) } else { (self.d, self.m) };
        format!("{a:02}/{b:02}/{}", self.y)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reminder {
    pub id: u64,
    pub title: String,
    pub note: String,
    pub date: Date,
    /// Minutes after midnight.
    pub time: u16,
    /// Already announced.
    pub fired: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Field {
    #[default]
    Title,
    Note,
}

/// Text being typed, with a caret (byte position on a character boundary).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextBox {
    pub text: String,
    pub caret: usize,
}

impl TextBox {
    pub fn new(text: &str) -> Self {
        Self { text: text.to_string(), caret: text.len() }
    }

    pub fn count(&self) -> usize {
        self.text.chars().count()
    }

    /// Insert as much of `s` as fits in `max` characters.
    pub fn insert(&mut self, s: &str, max: usize) {
        let s: String = s.chars().take(max.saturating_sub(self.count())).collect();
        self.text.insert_str(self.caret, &s);
        self.caret += s.len();
    }

    fn before(&self) -> usize {
        self.text[..self.caret].char_indices().next_back().map_or(0, |(i, _)| i)
    }

    fn after(&self) -> usize {
        self.text[self.caret..].chars().next().map_or(self.caret, |c| self.caret + c.len_utf8())
    }

    pub fn backspace(&mut self) {
        let i = self.before();
        self.text.replace_range(i..self.caret, "");
        self.caret = i;
    }

    pub fn delete_word(&mut self) {
        let t = self.text[..self.caret].trim_end();
        let i = t.rfind(char::is_whitespace).map_or(0, |i| i + t[i..].chars().next().map_or(1, char::len_utf8));
        self.text.replace_range(i..self.caret, "");
        self.caret = i;
    }

    pub fn delete(&mut self) {
        let i = self.after();
        self.text.replace_range(self.caret..i, "");
    }

    pub fn left(&mut self) {
        self.caret = self.before();
    }

    pub fn right(&mut self) {
        self.caret = self.after();
    }

    pub fn home(&mut self) {
        self.caret = self.text[..self.caret].rfind('\n').map_or(0, |i| i + 1);
    }

    pub fn end(&mut self) {
        self.caret = self.text[self.caret..].find('\n').map_or(self.text.len(), |i| self.caret + i);
    }
}

/// The reminder being written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    /// `None` = a new one.
    pub id: Option<u64>,
    pub title: TextBox,
    pub note: TextBox,
    pub field: Field,
    pub date: Date,
    pub time: u16,
}

#[derive(Clone, Debug, Default)]
pub struct Calendar {
    pub items: Vec<Reminder>,
    pub today: Date,
    /// Chosen day; its month is the one shown.
    pub day: Date,
    pub draft: Option<Draft>,
}

fn path() -> Option<PathBuf> {
    std::env::var("APPDATA").ok().map(|a| PathBuf::from(a).join("RustTM").join("reminders.json"))
}

impl Calendar {
    pub fn load() -> Self {
        let p = path();
        let items = match p.as_ref().and_then(|p| std::fs::read(p).ok()) {
            Some(b) => serde_json::from_slice(&b).unwrap_or_else(|_| {
                // Unreadable: keep it aside instead of overwriting it with the next reminder.
                if let Some(p) = &p {
                    let _ = std::fs::rename(p, p.with_extension("json.broken"));
                }
                Vec::new()
            }),
            None => Vec::new(),
        };
        Self { items, ..Default::default() }
    }

    /// False when the file couldn't be written.
    pub fn save(&self) -> bool {
        let Some(p) = path() else { return false };
        let _ = p.parent().map(std::fs::create_dir_all);
        // Write + rename: a crash never leaves half a file.
        let tmp = p.with_extension("json.tmp");
        serde_json::to_vec_pretty(&self.items).is_ok_and(|b| std::fs::write(&tmp, b).is_ok() && std::fs::rename(&tmp, &p).is_ok())
    }

    pub fn set_today(&mut self, t: Date) {
        if self.today != t {
            if self.day == self.today || self.day.y == 0 {
                self.day = t;
            }
            self.today = t;
        }
    }

    /// Start a new reminder on the chosen day; `now` = minutes after midnight.
    pub fn begin(&mut self, now: u16) {
        // The next full hour today, else 9:00.
        let time = if self.day == self.today { ((now / 60 + 1) * 60).min(23 * 60 + 55) } else { 9 * 60 };
        self.draft = Some(Draft { date: self.day, time, ..Default::default() });
    }

    pub fn edit(&mut self, id: u64) {
        if let Some(r) = self.items.iter().find(|r| r.id == id) {
            self.draft = Some(Draft {
                id: Some(id),
                title: TextBox::new(&r.title),
                note: TextBox::new(&r.note),
                field: Field::Title,
                date: r.date,
                time: r.time,
            });
        }
    }

    /// Keep the draft. `Err` says what's missing.
    pub fn commit(&mut self, now: (Date, u16)) -> Result<(), &'static str> {
        let Some(d) = &self.draft else { return Ok(()) };
        let title = d.title.text.trim();
        if title.is_empty() {
            return Err("Give the reminder a title first");
        }
        if d.id.is_none() && self.items.len() >= MAX_REMINDERS {
            return Err("That's 1000 reminders: delete a few old ones first");
        }
        let r = Reminder {
            id: d.id.unwrap_or_else(|| self.items.iter().map(|r| r.id).max().unwrap_or(0) + 1),
            title: title.to_string(),
            note: d.note.text.trim_end().to_string(),
            date: d.date,
            time: d.time,
            // Written down for a time that has passed: a note, nothing to announce.
            fired: (d.date, d.time) < now,
        };
        self.items.retain(|x| x.id != r.id);
        self.items.push(r);
        self.items.sort_by_key(|r| (r.date, r.time, r.id));
        self.draft = None;
        Ok(())
    }

    pub fn delete(&mut self, id: u64) {
        self.items.retain(|r| r.id != id);
        if self.draft.as_ref().is_some_and(|d| d.id == Some(id)) {
            self.draft = None;
        }
    }

    pub fn on(&self, d: Date) -> impl Iterator<Item = &Reminder> {
        self.items.iter().filter(move |r| r.date == d)
    }

    /// Reminders whose time has come; each is returned once.
    pub fn due(&mut self, now: (Date, u16)) -> Vec<Reminder> {
        let mut v = Vec::new();
        for r in &mut self.items {
            if !r.fired && (r.date, r.time) <= now {
                r.fired = true;
                v.push(r.clone());
            }
        }
        v
    }
}

/// 14:05, or 2:05 PM.
pub fn time_text(min: u16, h24: bool) -> String {
    let (h, m) = (min / 60, min % 60);
    if h24 {
        format!("{h:02}:{m:02}")
    } else {
        format!("{}:{m:02} {}", if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const D: Date = Date { y: 2026, m: 12, d: 22 };

    #[test]
    fn dates() {
        assert_eq!(D.weekday(), 2);
        assert_eq!(Date { y: 2024, m: 2, d: 29 }.weekday(), 4);
        assert_eq!(D.text(false), "22/12/2026");
        assert_eq!(D.text(true), "12/22/2026");
        assert_eq!(D.add_months(1), Date { y: 2027, m: 1, d: 22 });
        assert_eq!(Date { y: 2027, m: 1, d: 31 }.add_months(1), Date { y: 2027, m: 2, d: 28 });
        assert_eq!(Date { y: 2027, m: 1, d: 31 }.add_months(-13).m, 12);
        assert_eq!((time_text(0, false), time_text(845, false), time_text(845, true)), ("12:00 AM".into(), "2:05 PM".into(), "14:05".into()));
    }

    #[test]
    fn typing() {
        let mut t = TextBox::default();
        t.insert("موعد الطبيب", 100);
        t.left();
        t.backspace();
        t.insert("ي", 100);
        assert_eq!(t.text, "موعد الطبيب");
        t.end();
        t.delete_word();
        assert_eq!(t.text, "موعد ");
        t.insert(&"x".repeat(200), 100);
        assert_eq!(t.count(), 100);
        let mut t = TextBox::new("one\ntwo");
        t.home();
        assert_eq!(t.caret, 4);
        t.delete();
        assert_eq!(t.text, "one\nwo");
    }

    #[test]
    fn reminders() {
        let mut c = Calendar::default();
        c.set_today(D);
        c.begin(14 * 60 + 7);
        assert_eq!(c.draft.as_ref().unwrap().time, 15 * 60);
        assert!(c.commit((D, 847)).is_err());
        c.draft.as_mut().unwrap().title.insert("Gym", MAX_TITLE);
        c.commit((D, 847)).unwrap();
        assert!(c.due((D, 899)).is_empty());
        assert_eq!(c.due((D, 900)).len(), 1);
        assert!(c.due((D, 901)).is_empty());
        c.edit(1);
        c.draft.as_mut().unwrap().time = 1000;
        c.commit((D, 901)).unwrap();
        assert_eq!((c.items.len(), c.items[0].fired), (1, false));
        c.delete(1);
        assert_eq!(c.on(D).count(), 0);
        c.begin(23 * 60 + 58);
        assert!(c.draft.unwrap().time < 1440);
    }
}
