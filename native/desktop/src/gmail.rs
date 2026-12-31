//! Read-only port of the web `/gmail` pages: search, message text and attachments.
//! E-mail content is untrusted: it is shown as plain text only, and files are read from inside
//! the vault folder alone.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use mail_parser::{MessageParser, decoders::html::html_to_text};
use rusqlite::{Connection, OptionalExtension as _};
use unicode_casefold::UnicodeCaseFold as _;

use crate::dashboard::{DashboardError, ManagedRoots, lexical_path, open_index};
use crate::timeline::{date_range_problem, email_date, parse_instant};

pub const PAGE_SIZE: usize = 20;
// More text than this is not laid out on screen; the original stays in the archived file.
pub const BODY_LIMIT: usize = 100_000;
pub const FILE_LIMIT: u64 = 32 * 1024 * 1024;

/// Why the message's file did not give its whole text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyGap {
    /// Only the first `FILE_LIMIT` bytes were read.
    Cut,
    /// The file is there and could not be read.
    Unread,
}

/// The filters as typed. An empty field does not filter.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GmailQuery {
    /// Looked for in the sender, the subject and the snippet.
    pub text: String,
    pub sender: String,
    pub date_from: String,
    pub date_to: String,
    pub with_attachments: bool,
    /// Starting at 1; 0 also means the first page.
    pub page: usize,
}

impl GmailQuery {
    pub fn problem(&self) -> Option<&'static str> {
        date_range_problem(&self.date_from, &self.date_to)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GmailData {
    pub items: Vec<GmailSummary>,
    pub total: usize,
    pub page: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GmailSummary {
    pub id: i64,
    pub sender: String,
    pub subject: String,
    pub snippet: String,
    /// The `Date` header as archived.
    pub date: String,
    pub attachments: usize,
    /// The archived `.eml` is on disk.
    pub exists: bool,
    /// The `.eml` path as the index records it, when it has one.
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GmailMessage {
    pub id: i64,
    pub sender: String,
    pub recipients: String,
    pub cc: String,
    pub subject: String,
    pub date: String,
    /// `None` when no readable body was found.
    pub body: Option<String>,
    pub body_cut: bool,
    /// The body may be partial or missing for a reason other than the message having none.
    pub gap: Option<BodyGap>,
    /// The archived `.eml`, when it is on disk inside the vault.
    /// The `.eml` path as the index records it.
    pub path: Option<String>,
    pub file: Option<PathBuf>,
    pub attachments: Vec<GmailAttachment>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GmailAttachment {
    pub name: String,
    pub mime_type: String,
    pub size_bytes: i64,
    /// Where it is, when it is on disk inside the vault.
    pub file: Option<PathBuf>,
}

struct Row {
    summary: GmailSummary,
    path: Option<String>,
    order: Option<i64>,
    day: Option<String>,
}

// shortcut: every search reads the whole message table, as the timeline does; index it if large
// archives make searching or paging slow.
pub fn read_gmail(root: &Path, query: &GmailQuery) -> Result<GmailData, DashboardError> {
    let (configured, root, connection) = open_index(root)?;
    let mut rows = read_rows(&connection).map_err(|_| DashboardError::IndexUnreadable)?;
    drop(connection);

    let text = casefold(query.text.trim());
    let sender = casefold(query.sender.trim());
    let (from, to) = (query.date_from.trim(), query.date_to.trim());
    rows.retain(|row| {
        let item = &row.summary;
        let holds = |value: &str, wanted: &str| casefold(value).contains(wanted);
        (text.is_empty()
            || holds(&item.sender, &text)
            || holds(&item.subject, &text)
            || holds(&item.snippet, &text))
            && (sender.is_empty() || holds(&item.sender, &sender))
            && (from.is_empty() || row.day.as_deref().is_some_and(|day| day >= from))
            && (to.is_empty() || row.day.as_deref().is_some_and(|day| day <= to))
            && (!query.with_attachments || item.attachments > 0)
    });
    // Newest first; messages without a usable date come last.
    rows.sort_by(|left, right| (right.order, right.summary.id).cmp(&(left.order, left.summary.id)));

    let total = rows.len();
    let page = query.page.clamp(1, total.div_ceil(PAGE_SIZE).max(1));
    let managed = ManagedRoots::new(&configured, &root, &["vault"]);
    let items = rows
        .into_iter()
        .skip((page - 1) * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(|row| {
            let path = row.path.filter(|path| !path.is_empty());
            GmailSummary {
                exists: archived(&managed, path.as_deref()).is_some(),
                path,
                ..row.summary
            }
        })
        .collect();
    Ok(GmailData { items, total, page })
}

fn read_rows(connection: &Connection) -> rusqlite::Result<Vec<Row>> {
    let mut statement = connection.prepare(
        "SELECT m.id, CAST(m.sender AS TEXT), CAST(m.subject AS TEXT), CAST(m.snippet AS TEXT),
                CAST(m.message_date AS TEXT), CAST(m.eml_path AS TEXT), COUNT(a.id)
         FROM gmail_messages m
         LEFT JOIN gmail_attachments a ON a.gmail_message_id = m.id
         GROUP BY m.id",
    )?;
    let rows = statement.query_map([], |row| {
        let date = column(row, 4)?;
        let value = email_date(&date).unwrap_or_else(|| date.clone());
        // Sorting and filtering do not need a confirmed instant, so a time with no zone counts
        // as UTC here (RFC 5322 `-0000`).
        let order = parse_instant(&value)
            .or_else(|| parse_instant(&format!("{value}Z")))
            .map(|(order, _)| order);
        Ok(Row {
            day: order.and_then(|_| value.get(..10).map(str::to_owned)),
            order,
            path: row.get(5)?,
            summary: GmailSummary {
                id: row.get(0)?,
                sender: unescape(&column(row, 1)?),
                subject: unescape(&column(row, 2)?),
                snippet: unescape(&column(row, 3)?),
                date,
                attachments: row.get::<_, i64>(6)?.try_into().unwrap_or(0),
                exists: false,
                path: None,
            },
        })
    })?;
    rows.collect()
}

pub fn read_gmail_message(root: &Path, id: i64) -> Result<GmailMessage, DashboardError> {
    let (configured, root, connection) = open_index(root)?;
    let managed = ManagedRoots::new(&configured, &root, &["vault"]);
    let unreadable = |_| DashboardError::IndexUnreadable;

    let (mut message, path) = connection
        .query_row(
            "SELECT CAST(sender AS TEXT), CAST(recipients AS TEXT), CAST(cc AS TEXT),
                    CAST(subject AS TEXT), CAST(message_date AS TEXT), CAST(eml_path AS TEXT)
             FROM gmail_messages WHERE id = ?1",
            [id],
            |row| {
                let message = GmailMessage {
                    id,
                    sender: unescape(&column(row, 0)?),
                    recipients: unescape(&column(row, 1)?),
                    cc: unescape(&column(row, 2)?),
                    subject: unescape(&column(row, 3)?),
                    date: column(row, 4)?,
                    ..GmailMessage::default()
                };
                Ok((message, row.get::<_, Option<String>>(5)?))
            },
        )
        .map_err(unreadable)?;
    message.file = archived(&managed, path.as_deref());
    message.path = path.filter(|path| !path.is_empty());

    let mut statement = connection
        .prepare(
            "SELECT CAST(filename AS TEXT), CAST(mime_type AS TEXT), size, CAST(path AS TEXT)
             FROM gmail_attachments WHERE gmail_message_id = ?1 ORDER BY id",
        )
        .map_err(unreadable)?;
    message.attachments = statement
        .query_map([id], |row| {
            Ok(GmailAttachment {
                name: unescape(&column(row, 0)?),
                mime_type: column(row, 1)?,
                size_bytes: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                file: archived(&managed, row.get::<_, Option<String>>(3)?.as_deref()),
            })
        })
        .and_then(Iterator::collect)
        .map_err(unreadable)?;

    // Older indexes, and Takeout imports, may hold no stored body; the `.eml` is read then.
    let stored: Option<(Option<String>, Option<String>)> = connection
        .query_row(
            "SELECT CAST(body_text AS TEXT), CAST(body_html_path AS TEXT)
             FROM gmail_bodies WHERE gmail_message_id = ?1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .unwrap_or(None);
    let mut gap = None;
    let mut body = stored
        .and_then(|(text, html)| {
            text.filter(|text| !text.trim().is_empty()).or_else(|| {
                let (bytes, unread) = read_limited(&archived(&managed, html.as_deref())?);
                gap = unread;
                Some(html_to_text(&String::from_utf8_lossy(&bytes)))
            })
        })
        // Blank stored text, as from an empty HTML file, must still let the `.eml` be read.
        .filter(|body| !body.trim().is_empty());
    if body.is_none()
        && let Some(file) = message.file.as_deref()
    {
        // The `.eml` now answers for the body, whatever happened to the HTML.
        let (bytes, unread) = read_limited(file);
        gap = unread;
        body = MessageParser::default()
            .parse(&bytes)
            .and_then(|parsed| parsed.body_text(0).map(|text| text.into_owned()))
            .filter(|body| !body.trim().is_empty());
    }
    message.gap = gap;
    if let Some(mut body) = body {
        if let Some((end, _)) = body.char_indices().nth(BODY_LIMIT) {
            body.truncate(end);
            message.body_cut = true;
        }
        message.body = Some(body);
    }
    Ok(message)
}

// A file the index names, only when it is on disk inside the vault. The returned path has no
// verbatim prefix, which the file manager does not accept.
fn archived(managed: &ManagedRoots, value: Option<&str>) -> Option<PathBuf> {
    let path = managed.allowed_path(value)?;
    path.is_file().then(|| lexical_path(&path)).flatten()
}

// The first `FILE_LIMIT` bytes, and why they are not the whole file, if they are not. One byte
// more is asked for, so that a cut is told apart from a file of exactly the limit.
fn read_limited(path: &Path) -> (Vec<u8>, Option<BodyGap>) {
    let mut bytes = Vec::new();
    let read = std::fs::File::open(path)
        .and_then(|file| file.take(FILE_LIMIT + 1).read_to_end(&mut bytes));
    if read.is_err() {
        return (Vec::new(), Some(BodyGap::Unread));
    }
    let cut = bytes.len() as u64 > FILE_LIMIT;
    bytes.truncate(FILE_LIMIT as usize);
    (bytes, cut.then_some(BodyGap::Cut))
}

fn column(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>(index)?.unwrap_or_default())
}

fn casefold(value: &str) -> String {
    value.case_fold().collect()
}

// The HTML entities the Gmail API leaves in snippets, as the web page's `html.unescape`. Angle
// brackets around addresses are text here, so no tag is ever removed.
fn unescape(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        result.push_str(&rest[..start]);
        rest = &rest[start..];
        let entity = rest
            .find(';')
            .filter(|end| *end <= 10)
            .and_then(|end| Some((entity(&rest[1..end])?, end)));
        match entity {
            Some((character, end)) => {
                result.push(character);
                rest = &rest[end + 1..];
            }
            None => {
                result.push('&');
                rest = &rest[1..];
            }
        }
    }
    result.push_str(rest);
    result
}

fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                None => number.parse().ok()?,
            };
            char::from_u32(code)?
        }
    })
}
