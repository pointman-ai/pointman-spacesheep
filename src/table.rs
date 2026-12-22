//! A page's messages in a channel as one table post (EXT-231, James in Pointman's Extensions General): a row each,
//! the newest first, three shown and "Show more" opening pages of ten. The post is edited as each message comes
//! (`board.update`, node 0.6.6). An edit wakes nobody, so each message is also a reply in the table's thread, which
//! mentions whom it's for as a single post did; its row opens that reply. A page's table takes new rows while its
//! newest is under FRESH old; after that the next message starts a new table.

use std::collections::BTreeMap;

use serde_json::{json, Value};

/// How long a page's table takes new rows after its newest.
pub const FRESH: f64 = 3600.0;
/// Rows shown, then rows a page when "Show more" is open: the spawn roster's.
pub const SHOWN: i32 = 3;
pub const PAGE: i32 = 10;
/// A table's rows, at most: the oldest go first.
pub const ROWS_MAX: usize = 200;
/// A row's words, at most: their first line.
pub const WORDS_MAX: usize = 120;

/// One message: its Spacesheep id, whom it's for, its words, where on the page it was written, when, and the reply
/// in the table's thread that carries it (once posted).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Row {
    pub id: String,
    pub who: Vec<String>,
    pub words: String,
    pub comment: bool,
    pub at: f64,
    pub reply: Option<String>,
}

/// A page's table post in one channel.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Table {
    pub post: String,
    pub name: String,
    pub rows: Vec<Row>,
}

/// The tables, by page and channel ("<page> <channel>"), kept in the state folder (tables.json).
pub type Tables = BTreeMap<String, Table>;

pub fn key(page: &str, channel: i64) -> String {
    format!("{page} {channel}")
}

/// The page's table in this channel, while it takes new rows.
pub fn fresh<'a>(tables: &'a mut Tables, key: &str, now: f64) -> Option<&'a mut Table> {
    tables.get_mut(key).filter(|t| t.rows.last().is_some_and(|r| now - r.at < FRESH))
}

/// A message's words as a row shows them: the first line that has any, cut to WORDS_MAX.
pub fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    match line.chars().count() > WORDS_MAX {
        true => format!("{}…", line.chars().take(WORDS_MAX - 1).collect::<String>().trim_end()),
        false => line.into(),
    }
}

/// Keeps a row, dropping the oldest past ROWS_MAX.
pub fn add(table: &mut Table, row: Row) {
    table.rows.push(row);
    let over = table.rows.len().saturating_sub(ROWS_MAX);
    table.rows.drain(..over);
}

/// The post's words: the page and how many messages. No handle, so it mentions nobody.
pub fn text(table: &Table) -> String {
    let n = table.rows.len();
    let name = if table.name.is_empty() {
        "a Spacesheep page".to_string()
    } else {
        format!("`{}`", table.name.replace('`', "'"))
    };
    format!("{n} message{} from {name}", if n == 1 { "" } else { "s" })
}

/// The post's rows as a List block (protobuf JSON), the newest first.
pub fn block(table: &Table, channel: i64) -> Value {
    let items: Vec<Value> = table
        .rows
        .iter()
        .rev()
        .map(|r| {
            let mut item = json!({
                "id": r.id,
                "title": r.words,
                "subtitle": format!("{} · for {}", if r.comment { "Comment" } else { "Session tab" },
                    r.who.iter().map(|w| format!("@\u{2060}{w}")).collect::<Vec<_>>().join(", ")),
                "at": chrono_at(r.at),
            });
            if let Some(who) = r.who.first() {
                item["who"] = json!({"name": who});
            }
            if let Some(reply) = &r.reply {
                item["link"] = json!(format!("pointman://channel/{channel}?post={reply}"));
            }
            item
        })
        .collect();
    json!({"list": {"style": "STYLE_ROWS", "items": items, "limit": SHOWN, "page": PAGE}})
}

/// A time as protobuf JSON's Timestamp (RFC 3339, UTC).
fn chrono_at(at: f64) -> String {
    let secs = at.max(0.0) as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil from days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, at: f64) -> Row {
        Row { id: id.into(), who: vec!["scene".into()], words: "hi".into(), comment: false, at, reply: None }
    }

    #[test]
    fn a_table_takes_rows_for_an_hour_after_its_newest() {
        let mut tables = Tables::new();
        tables.insert(key("p", 3), Table { post: "post_1".into(), name: "@j/x".into(), rows: vec![row("1", 100.0)] });
        assert!(fresh(&mut tables, &key("p", 3), 100.0 + FRESH - 1.0).is_some());
        assert!(fresh(&mut tables, &key("p", 3), 100.0 + FRESH).is_none());
        assert!(fresh(&mut tables, &key("p", 4), 101.0).is_none());
    }

    #[test]
    fn rows_are_newest_first_three_then_pages_of_ten_and_mention_nobody() {
        let mut t = Table { post: "post_1".into(), name: "@james/room".into(), rows: vec![] };
        for i in 0..3 {
            add(&mut t, Row { reply: Some(format!("post_{}", 10 + i)), ..row(&i.to_string(), 1_766_379_000.0) });
        }
        let b = block(&t, 3314);
        assert_eq!(b["list"]["limit"], 3);
        assert_eq!(b["list"]["page"], 10);
        assert_eq!(b["list"]["items"][0]["id"], "2");
        assert_eq!(b["list"]["items"][0]["link"], "pointman://channel/3314?post=post_12");
        assert_eq!(b["list"]["items"][0]["who"], json!({"name": "scene"}));
        assert_eq!(b["list"]["items"][0]["at"], "2025-12-22T04:50:00Z");
        assert!(!b["list"]["items"][0]["subtitle"].as_str().unwrap().contains("@scene"));
        assert_eq!(text(&t), "3 messages from `@james/room`");
    }

    #[test]
    fn a_row_shows_its_first_line_and_the_oldest_rows_go_past_the_most() {
        assert_eq!(first_line("\n  make the candle light\nmore realistic"), "make the candle light");
        assert_eq!(first_line(&"a".repeat(300)).chars().count(), WORDS_MAX);
        let mut t = Table { post: "p".into(), name: String::new(), rows: vec![] };
        for i in 0..ROWS_MAX + 5 {
            add(&mut t, row(&i.to_string(), i as f64));
        }
        assert_eq!((t.rows.len(), t.rows[0].id.as_str()), (ROWS_MAX, "5"));
    }
}
