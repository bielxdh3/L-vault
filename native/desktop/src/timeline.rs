//! Read-only port of `timeline_query.py`: e-mails, photos and videos in chronological order.
//! It reads the index only; archive paths and hashes never leave this module.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use rusqlite::{Connection, Row};
use unicode_casefold::UnicodeCaseFold;

use crate::dashboard::{DashboardError, open_index};

pub const PAGE_SIZE: usize = 20;

/// The filters as typed. An empty field does not filter.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineQuery {
    pub source: String,
    pub media_type: String,
    pub date_from: String,
    pub date_to: String,
    pub person: String,
    pub location: String,
    /// Starting at 1; 0 also means the first page.
    pub page: usize,
}

impl TimelineQuery {
    /// Why the dates cannot be applied, in the words shown to the user.
    pub fn problem(&self) -> Option<&'static str> {
        date_range_problem(&self.date_from, &self.date_to)
    }
}

// Why a typed date range cannot be applied, in the words shown to the user.
pub(crate) fn date_range_problem(from: &str, to: &str) -> Option<&'static str> {
    let (from, to) = (from.trim(), to.trim());
    if [from, to]
        .iter()
        .any(|value| !value.is_empty() && parse_date(value).is_none())
    {
        return Some("Use datas no formato AAAA-MM-DD.");
    }
    (!from.is_empty() && !to.is_empty() && from > to)
        .then_some("A data inicial não pode ser depois da data final.")
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineData {
    pub items: Vec<TimelineItem>,
    pub total: usize,
    pub page: usize,
    pub sources: Vec<String>,
    pub media_types: Vec<String>,
    pub location_available: bool,
}

/// The row a timeline event or archived copy opens on its detail screen.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimelineDetail {
    /// The row id in `gmail_messages`.
    Gmail(i64),
    /// The row id in `photo_items`.
    Photo(i64),
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineCopy {
    pub title: String,
    pub detail: Option<TimelineDetail>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct TimelineItem {
    pub source: String,
    pub identity: String,
    pub media_type: String,
    pub title: String,
    pub summary: String,
    /// The chosen date evidence; `None` when no field holds a valid date.
    pub timestamp: Option<Timestamp>,
    /// The row this event opens, when the index gave one.
    pub detail: Option<TimelineDetail>,
    /// The other archived copies of the same content.
    pub copies: Vec<TimelineCopy>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Timestamp {
    pub value: String,
    pub field: &'static str,
    pub source: &'static str,
    pub confidence: Confidence,
    /// A time of day with a time zone, not only a date.
    pub has_time: bool,
    // Ordering key in microseconds since 1970; day-only evidence uses its written day's start.
    pub(crate) order_key: i64,
}

impl Timestamp {
    /// Exact times use UTC; day-only evidence keeps the calendar day written by its source.
    pub(crate) fn group_day(&self) -> String {
        let days = self.order_key.div_euclid(86_400_000_000);
        let shifted = days + 719_468;
        let era = shifted.div_euclid(146_097);
        let day_of_era = shifted - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let mut year = year_of_era + era * 400;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_part = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_part + 2) / 5 + 1;
        let month = month_part + if month_part < 10 { 3 } else { -9 };
        year += if month <= 2 { 1 } else { 0 };
        format!("{year:04}-{month:02}-{day:02}")
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Confidence {
    Low,
    Medium,
    High,
}

struct Candidate {
    item: TimelineItem,
    digest: Option<String>,
    people: Vec<String>,
    display_names: Vec<String>,
    location: Option<String>,
}

// shortcut: every call reads and ranks the whole catalog, as the Python query does; keep a derived
// index if large archives make filtering or paging slow.
pub fn read_timeline(root: &Path, query: &TimelineQuery) -> Result<TimelineData, DashboardError> {
    let (_, _, connection) = open_index(root)?;
    let snapshot = connection
        .unchecked_transaction()
        .map_err(|_| DashboardError::IndexUnreadable)?;
    let has_location = has_location_column(&snapshot)?;
    let mut candidates = read_emails(&snapshot)?;
    candidates.extend(read_photos(&snapshot, has_location)?);
    drop(snapshot);
    // As the web page: the filter is offered only when some record has a location.
    let location_available = candidates
        .iter()
        .filter_map(|entry| entry.location.as_deref())
        .any(|location| !location.trim().is_empty());

    let has_emails = candidates.iter().any(|entry| entry.item.source == "gmail");
    let mut media_types = BTreeSet::new();
    let mut has_photos = false;
    for entry in &candidates {
        media_types.insert(entry.item.media_type.clone());
        has_photos |= entry.item.source == "photos";
    }
    let sources = [("gmail", has_emails), ("photos", has_photos)]
        .into_iter()
        .filter(|(_, present)| *present)
        .map(|(source, _)| source.to_owned())
        .collect();

    // Copies are grouped before filtering and paging, so both see one event per content.
    let mut matching: Vec<TimelineItem> = group_copies(candidates)
        .into_iter()
        .filter(|entry| matches(entry, query))
        .map(|entry| entry.item)
        .collect();
    matching.sort_by(|left, right| sort_key(left).cmp(&sort_key(right)));

    let total = matching.len();
    let page = query.page.clamp(1, total.div_ceil(PAGE_SIZE).max(1));
    Ok(TimelineData {
        items: matching
            .into_iter()
            .skip((page - 1) * PAGE_SIZE)
            .take(PAGE_SIZE)
            .collect(),
        total,
        page,
        sources,
        media_types: media_types.into_iter().collect(),
        location_available,
    })
}

// Precision keeps day-only and confirmed-time headings contiguous on a midnight tie.
fn sort_key(item: &TimelineItem) -> (bool, i64, bool, &str, &str, &str) {
    (
        item.timestamp.is_none(),
        item.timestamp.as_ref().map_or(0, |time| time.order_key),
        item.timestamp.as_ref().is_some_and(|time| time.has_time),
        &item.source,
        &item.media_type,
        &item.identity,
    )
}

fn matches(entry: &Candidate, query: &TimelineQuery) -> bool {
    let item = &entry.item;
    let exact = |wanted: &str, actual: &str| wanted.trim().is_empty() || wanted.trim() == actual;
    // The calendar date as written in the evidence, not converted to another time zone.
    let day = item
        .timestamp
        .as_ref()
        .and_then(|time| time.value.get(..10));
    let (from, to) = (query.date_from.trim(), query.date_to.trim());
    let person = casefold(query.person.trim());
    let display_name = casefold(
        &query
            .person
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    exact(&query.source, &item.source)
        && exact(&query.media_type, &item.media_type)
        && (from.is_empty() || day.is_some_and(|day| day >= from))
        && (to.is_empty() || day.is_some_and(|day| day <= to))
        && (person.is_empty()
            || entry.people.contains(&person)
            || entry.display_names.contains(&display_name))
        && (query.location.trim().is_empty()
            || entry.location.as_deref() == Some(query.location.trim()))
}

// One entry per (source, media type, content hash); rows without a valid hash stay separate. The
// copy with the best date evidence represents the group.
fn group_copies(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut groups: HashMap<(String, String, bool, String), Vec<Candidate>> = HashMap::new();
    for entry in candidates {
        let (hashed, content) = match &entry.digest {
            Some(digest) => (true, digest.clone()),
            None => (false, entry.item.identity.clone()),
        };
        let key = (
            entry.item.source.clone(),
            entry.item.media_type.clone(),
            hashed,
            content,
        );
        groups.entry(key).or_default().push(entry);
    }

    groups
        .into_values()
        .filter_map(|mut group| {
            group.sort_by(|left, right| left.item.identity.cmp(&right.item.identity));
            let best = (0..group.len()).min_by_key(|&index| {
                let time = group[index].item.timestamp.as_ref();
                (
                    std::cmp::Reverse(time.map(|time| (time.confidence, time.has_time))),
                    time.map(|time| (time.field, time.source, time.value.as_str())),
                    index,
                )
            })?;
            let mut chosen = group.swap_remove(best);
            group.sort_by(|left, right| left.item.identity.cmp(&right.item.identity));
            chosen.item.copies = group
                .into_iter()
                .map(|copy| TimelineCopy {
                    title: copy.item.title,
                    detail: copy.item.detail,
                })
                .collect();
            Some(chosen)
        })
        .collect()
}

fn has_location_column(connection: &Connection) -> Result<bool, DashboardError> {
    connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('photo_items') WHERE name = 'location')",
            [],
            |row| row.get(0),
        )
        .map_err(|_| DashboardError::IndexUnreadable)
}

fn read_rows(
    connection: &Connection,
    sql: &str,
    candidate: fn(&Row<'_>) -> rusqlite::Result<Candidate>,
) -> Result<Vec<Candidate>, DashboardError> {
    let read = || -> rusqlite::Result<Vec<Candidate>> {
        connection
            .prepare(sql)?
            .query_map([], |row| candidate(row))?
            .collect()
    };
    read().map_err(|_| DashboardError::IndexUnreadable)
}

// A column read as text; NULL and empty are both "nothing".
fn text(row: &Row<'_>, column: usize) -> rusqlite::Result<Option<String>> {
    Ok(row
        .get::<_, Option<String>>(column)?
        .filter(|value| !value.is_empty()))
}

fn read_emails(connection: &Connection) -> Result<Vec<Candidate>, DashboardError> {
    read_rows(
        connection,
        "SELECT id, CAST(gmail_id AS TEXT), CAST(subject AS TEXT),
                CAST(sender AS TEXT), CAST(recipients AS TEXT), CAST(cc AS TEXT),
                CAST(bcc AS TEXT), CAST(message_date AS TEXT), CAST(raw_sha256 AS TEXT)
         FROM gmail_messages",
        |row| {
            let id: i64 = row.get(0)?;
            let sender = text(row, 3)?;
            let mut people = Vec::new();
            let mut display_names = Vec::new();
            for header in [sender.clone(), text(row, 4)?, text(row, 5)?, text(row, 6)?]
                .into_iter()
                .flatten()
            {
                add_people(&header, &mut people, &mut display_names);
            }
            let timestamp = text(row, 7)?.and_then(|header| {
                let value = email_date(&header).unwrap_or(header);
                evidence(
                    value,
                    "message_date",
                    "email_date_header",
                    Confidence::Medium,
                )
            });
            Ok(Candidate {
                item: TimelineItem {
                    source: "gmail".to_owned(),
                    identity: match text(row, 1)? {
                        Some(gmail_id) => gmail_id,
                        None => id.to_string(),
                    },
                    media_type: "email".to_owned(),
                    title: text(row, 2)?.unwrap_or_else(|| "(Sem assunto)".to_owned()),
                    summary: sender.unwrap_or_default(),
                    timestamp,
                    detail: Some(TimelineDetail::Gmail(id)),
                    copies: Vec::new(),
                },
                digest: digest(text(row, 8)?),
                people,
                display_names,
                location: None,
            })
        },
    )
}

fn read_photos(
    connection: &Connection,
    has_location: bool,
) -> Result<Vec<Candidate>, DashboardError> {
    let location = if has_location {
        "CAST(location AS TEXT)"
    } else {
        "NULL"
    };
    read_rows(
        connection,
        &format!(
            "SELECT id, CAST(filename AS TEXT), CAST(media_type AS TEXT),
                    CAST(google_metadata_date AS TEXT), CAST(exif_date AS TEXT),
                    CAST(creation_date AS TEXT), CAST(sha256 AS TEXT), {location}
             FROM photo_items"
        ),
        |row| {
            let id: i64 = row.get(0)?;
            let mut dates = Vec::new();
            for (column, field, source, confidence) in [
                (
                    3,
                    "google_metadata_date",
                    "google_metadata",
                    Confidence::High,
                ),
                (4, "exif_date", "exif", Confidence::Medium),
                (5, "creation_date", "photo_index", Confidence::Low),
            ] {
                let Some(raw) = text(row, column)? else {
                    continue;
                };
                let exif = exif_day(&raw);
                // The indexer copies the EXIF text into `creation_date`; it is EXIF evidence.
                let (source, confidence) = if field == "creation_date" && exif.is_some() {
                    ("exif", Confidence::Medium)
                } else {
                    (source, confidence)
                };
                dates.extend(evidence(exif.unwrap_or(raw), field, source, confidence));
            }
            let timestamp = dates.into_iter().min_by_key(|time| {
                (
                    std::cmp::Reverse((time.confidence, time.has_time)),
                    time.field,
                )
            });
            Ok(Candidate {
                item: TimelineItem {
                    source: "photos".to_owned(),
                    media_type: text(row, 2)?.unwrap_or_else(|| "photo".to_owned()),
                    title: text(row, 1)?.unwrap_or_else(|| format!("Mídia {id}")),
                    identity: id.to_string(),
                    timestamp,
                    detail: Some(TimelineDetail::Photo(id)),
                    ..TimelineItem::default()
                },
                digest: digest(text(row, 6)?),
                people: Vec::new(),
                display_names: Vec::new(),
                location: text(row, 7)?,
            })
        },
    )
}

fn digest(value: Option<String>) -> Option<String> {
    value
        .filter(|value| value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|value| value.to_ascii_lowercase())
}

// Names and addresses use the same Unicode case folding as the person filter.
fn add_people(header: &str, people: &mut Vec<String>, display_names: &mut Vec<String>) {
    let (mut name, mut address, mut comment, mut bare_address) =
        (String::new(), String::new(), String::new(), String::new());
    let (mut quoted, mut angle, mut literal, mut depth, mut escaped) =
        (false, false, false, 0_u32, false);
    for character in header.chars().chain([',']) {
        let target = if depth > 0 {
            &mut comment
        } else if angle {
            &mut address
        } else {
            &mut name
        };
        if escaped {
            target.push(character);
            if depth == 0 && !angle {
                bare_address.push(character);
            }
            escaped = false;
            continue;
        }
        match character {
            '\\' => {
                if depth == 0 {
                    if angle {
                        address.push(character);
                    } else {
                        bare_address.push(character);
                    }
                }
                escaped = true;
            }
            '"' if depth == 0 => {
                if angle {
                    address.push(character);
                } else {
                    bare_address.push(character);
                }
                quoted = !quoted;
            }
            '(' if !quoted => depth += 1,
            ')' if !quoted && depth > 0 => depth -= 1,
            '[' if !quoted && depth == 0 => {
                literal = true;
                target.push(character);
                if !angle {
                    bare_address.push(character);
                }
            }
            ']' if !quoted && depth == 0 => {
                literal = false;
                target.push(character);
                if !angle {
                    bare_address.push(character);
                }
            }
            '<' if !quoted && depth == 0 => angle = true,
            '>' if !quoted && depth == 0 => angle = false,
            ':' if !quoted && !angle && !literal && depth == 0 => {
                // A group label describes the list; it is not one of its people.
                name.clear();
                comment.clear();
                bare_address.clear();
            }
            ',' | ';' if !quoted && !angle && !literal && depth == 0 => {
                // Without `<...>` the text is the address, and a comment is its name.
                if address.is_empty() {
                    let comment = std::mem::take(&mut comment);
                    if bare_address.contains('@') {
                        address = std::mem::take(&mut bare_address);
                        name = comment;
                    } else {
                        address = std::mem::replace(&mut name, comment);
                    }
                }
                let display_name = name.split_whitespace().collect::<Vec<_>>().join(" ");
                let display_name = casefold(&display_name);
                if !display_name.is_empty() && !display_names.contains(&display_name) {
                    display_names.push(display_name);
                }
                for part in [&name, &address] {
                    let part = casefold(part.trim());
                    if !part.is_empty() && !people.contains(&part) {
                        people.push(part);
                    }
                }
                name.clear();
                address.clear();
                comment.clear();
                bare_address.clear();
            }
            _ => {
                if !(depth == 0 && angle && !quoted && character.is_ascii_whitespace()) {
                    target.push(character);
                }
                if depth == 0 && !angle && (quoted || !character.is_ascii_whitespace()) {
                    bare_address.push(character);
                }
            }
        }
    }
}

fn casefold(value: &str) -> String {
    value.case_fold().collect()
}

// An EXIF `YYYY:MM:DD HH:MM:SS` value carries no time zone, so only its date is kept.
fn exif_day(value: &str) -> Option<String> {
    let (date, time) = value.split_once(' ')?;
    let date = date.replace(':', "-");
    parse_date(&date)?;
    (time.len() == 8 && parse_clock(time).is_some()).then_some(date)
}

pub(crate) fn evidence(
    value: String,
    field: &'static str,
    source: &'static str,
    confidence: Confidence,
) -> Option<Timestamp> {
    let (order_key, has_time) = parse_instant(&value)?;
    Some(Timestamp {
        value,
        field,
        source,
        confidence,
        has_time,
        order_key,
    })
}

// An ISO date, or an ISO date and time with a time zone. A time without one is not evidence.
pub(crate) fn parse_instant(value: &str) -> Option<(i64, bool)> {
    let Some((date, time)) = value.split_once('T') else {
        return Some((parse_date(value)? * 86_400_000_000, false));
    };
    let days = parse_date(date)?;
    let unknown_offset = time.ends_with("-00:00");
    let (clock, offset) = match time.strip_suffix('Z') {
        Some(clock) => (clock, 0),
        None => {
            let sign = time.find(['+', '-'])?;
            (&time[..sign], parse_offset(&time[sign..])?)
        }
    };
    let (clock, fraction) = clock.split_once('.').unwrap_or((clock, ""));
    if !fraction.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let micros: i64 = format!("{fraction:0<6}").get(..6)?.parse().ok()?;
    let seconds = parse_clock(clock)?;
    if unknown_offset {
        return Some((days * 86_400_000_000, false));
    }
    Some((
        (days * 86_400 + seconds - offset) * 1_000_000 + micros,
        true,
    ))
}

// Days since 1970-01-01 of a strict `YYYY-MM-DD`.
fn parse_date(value: &str) -> Option<i64> {
    let bytes = value.as_bytes();
    if bytes.len() != 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    days_from_civil(
        number(value.get(..4)?)?,
        number(value.get(5..7)?)?,
        number(value.get(8..)?)?,
    )
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let length = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=9999).contains(&year) || !(1..=length).contains(&day) {
        return None;
    }
    // Counted from March, so the leap day is the last day of its year.
    let year = if month <= 2 { year - 1 } else { year };
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year % 400 * 365 + year % 400 / 4 - year % 400 / 100 + day_of_year;
    Some(year / 400 * 146_097 + day_of_era - 719_468)
}

fn number(value: &str) -> Option<i64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

// Seconds since midnight of `HH:MM` or `HH:MM:SS`.
fn parse_clock(value: &str) -> Option<i64> {
    let mut parts = value.split(':');
    let hour = number(parts.next()?)?;
    let minute = number(parts.next()?)?;
    let second = parts.next().map_or(Some(0), number)?;
    (parts.next().is_none() && hour < 24 && minute < 60 && second < 60)
        .then_some(hour * 3600 + minute * 60 + second)
}

// Seconds east of UTC of `+HH:MM` or `+HHMM`.
fn parse_offset(value: &str) -> Option<i64> {
    let sign = match value.get(..1)? {
        "+" => 1,
        "-" => -1,
        _ => return None,
    };
    let digits = value[1..].replace(':', "");
    if digits.len() != 4 {
        return None;
    }
    let (hour, minute) = (number(digits.get(..2)?)?, number(digits.get(2..)?)?);
    (hour < 24 && minute < 60).then_some(sign * (hour * 3600 + minute * 60))
}

// Seconds east of UTC of the zone names RFC 5322 defines.
fn named_offset(zone: &str) -> Option<i64> {
    let hours = match zone.to_ascii_uppercase().as_str() {
        "UT" | "UTC" | "GMT" | "Z" => 0,
        "EDT" => -4,
        "EST" | "CDT" => -5,
        "CST" | "MDT" => -6,
        "MST" | "PDT" => -7,
        "PST" => -8,
        _ => return None,
    };
    Some(hours * 3600)
}

// An e-mail `Date` header (RFC 2822) as ISO text. `None` for anything else.
pub(crate) fn email_date(header: &str) -> Option<String> {
    let header = header.split('(').next()?;
    // The optional weekday ends at the first comma.
    let header = header.split_once(',').map_or(header, |(_, rest)| rest);
    let mut parts = header.split_whitespace();
    let day = number(parts.next()?)?;
    let name = parts.next()?.get(..3)?.to_ascii_lowercase();
    let month = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ]
    .iter()
    .position(|month| *month == name)? as i64
        + 1;
    let year = parts.next()?;
    let year = match (year.len(), number(year)?) {
        (1..=2, short) if short <= 68 => short + 2000,
        (1..=3, short) => short + 1900,
        (_, year) => year,
    };
    days_from_civil(year, month, day)?;
    let time = parts.next()?;
    let (clock, attached_zone) = match time.find(['+', '-']) {
        Some(sign) => (&time[..sign], Some(&time[sign..])),
        None => (time, None),
    };
    let clock = parse_clock(clock)?;
    let zone = match (attached_zone, parts.next()) {
        (Some(_), Some(_)) => return None,
        (Some(zone), None) => Some(zone),
        (None, zone) => zone,
    };
    let zone = match zone {
        // `-0000` states that the zone is unknown.
        Some("-0000") | None => String::new(),
        // So does a zone name RFC 5322 gives no offset for, such as `BRT` or `CET`.
        Some(zone)
            if zone.bytes().all(|byte| byte.is_ascii_alphabetic())
                && named_offset(zone).is_none() =>
        {
            String::new()
        }
        Some(zone) => {
            let seconds = parse_offset(zone).or_else(|| named_offset(zone))?;
            let sign = if seconds < 0 { '-' } else { '+' };
            let seconds = seconds.abs();
            format!("{sign}{:02}:{:02}", seconds / 3600, seconds % 3600 / 60)
        }
    };
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{zone}",
        clock / 3600,
        clock % 3600 / 60,
        clock % 60
    ))
}

#[cfg(test)]
mod tests {
    use super::{Confidence, add_people, evidence};

    #[test]
    fn add_people_normalizes_display_name_spaces_without_changing_local_part_spaces() {
        let (mut people, mut display_names) = (Vec::new(), Vec::new());
        add_people(
            "\"Alice  Smith\" <alice@example.invalid>, \"Bob\t Smith\" <bob@example.invalid>, \
             Carol <\"first  last\"@example.invalid>",
            &mut people,
            &mut display_names,
        );

        assert!(display_names.contains(&"alice smith".to_owned()));
        assert!(display_names.contains(&"bob smith".to_owned()));
        assert!(people.contains(&"\"first  last\"@example.invalid".to_owned()));
    }

    #[test]
    fn timestamp_group_day_uses_utc_for_confirmed_times_and_preserves_evidence() {
        for (value, utc_day) in [
            ("2026-01-01T23:30:00Z", "2026-01-01"),
            ("2026-01-02T00:15:00Z", "2026-01-02"),
            ("2026-01-02T00:15:00+00:00", "2026-01-02"),
            ("2026-01-01T22:00:00-03:00", "2026-01-02"),
        ] {
            let timestamp = evidence(
                value.to_owned(),
                "message_date",
                "email_date_header",
                Confidence::Medium,
            )
            .expect("timestamp with a valid time zone");

            assert_eq!(timestamp.group_day(), utc_day);
            assert_eq!(timestamp.value, value);
            assert!(timestamp.has_time);
        }
    }

    #[test]
    fn unknown_offset_keeps_the_source_day_without_time_precision() {
        let value = "2026-01-03T23:30:00-00:00";
        let timestamp = evidence(value.to_owned(), "exif_date", "exif", Confidence::Medium)
            .expect("valid EXIF date with unknown timezone");

        assert_eq!(timestamp.group_day(), "2026-01-03");
        assert_eq!(timestamp.value, value);
        assert!(!timestamp.has_time);
        assert_eq!(timestamp.order_key, 1_767_398_400_000_000);
    }
}
