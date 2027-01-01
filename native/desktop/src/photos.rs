//! Read-only port of the web `/fotos` pages: search, filters, previews and metadata.
//! Files are read from inside the vault folder alone, and nothing is written, not even a preview
//! cache.

use std::path::{Path, PathBuf};

use image::{DynamicImage, ImageDecoder as _, ImageReader, metadata::Orientation};
use rusqlite::{Connection, OptionalExtension as _};
use unicode_casefold::UnicodeCaseFold as _;

use crate::dashboard::{DashboardError, ManagedRoots, lexical_path, open_index};
use crate::timeline::{date_range_problem, parse_instant};

pub const PAGE_SIZE: usize = 40;
// The web preview's limit: a larger picture is not decoded.
const MAX_PIXELS: u64 = 20_000_000;
const IMAGE_EXTENSIONS: [&str; 6] = ["jpg", "jpeg", "png", "gif", "webp", "bmp"];
// `PHOTO_EXTS` and `VIDEO_EXTS` of `photos.py`: only these are handed to another application.
const MEDIA_EXTENSIONS: [&str; 16] = [
    "jpg", "jpeg", "png", "gif", "webp", "heic", "tif", "tiff", "bmp", "mp4", "mov", "avi", "mkv",
    "webm", "3gp", "m4v",
];

/// The filters as typed. An empty field does not filter.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhotoQuery {
    /// Looked for in the file name, the album and the dates.
    pub text: String,
    /// `photo` or `video`.
    pub media_type: String,
    pub album: String,
    pub camera: String,
    pub location: String,
    pub date_from: String,
    pub date_to: String,
    /// One of `SORTS`; empty means the newest first.
    pub sort: String,
    /// Starting at 1; 0 also means the first page.
    pub page: usize,
}

pub const SORTS: [&str; 5] = ["date_asc", "name_asc", "name_desc", "size_desc", "size_asc"];

impl PhotoQuery {
    pub fn problem(&self) -> Option<&'static str> {
        date_range_problem(&self.date_from, &self.date_to)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhotoData {
    pub items: Vec<PhotoItem>,
    pub total: usize,
    pub page: usize,
    /// The cameras and locations the index records, for the filters.
    pub cameras: Vec<String>,
    pub locations: Vec<String>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PhotoItem {
    pub id: i64,
    pub name: String,
    pub video: bool,
    /// The creation, Google, EXIF or import date, the first that is recorded.
    pub date: String,
    pub size_bytes: i64,
    pub mime_type: String,
    pub width: i64,
    pub height: i64,
    pub album: String,
    pub camera: String,
    pub location: String,
    /// The path as the index records it.
    pub path: String,
    /// Where it is, when it is on disk inside the vault.
    pub file: Option<PathBuf>,
}

/// A decoded preview, ready to draw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Preview {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Whether the file has a photo or video name, so opening it cannot run a program.
pub fn is_media(path: &Path) -> bool {
    has_extension(path, &MEDIA_EXTENSIONS)
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extensions
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

// shortcut: every search reads the whole photo table, as the Gmail screen does; index it if large
// archives make searching or paging slow.
pub fn read_photos(root: &Path, query: &PhotoQuery) -> Result<PhotoData, DashboardError> {
    let (configured, root, connection) = open_index(root)?;
    let mut items = read_rows(&connection).map_err(|_| DashboardError::IndexUnreadable)?;
    drop(connection);

    let cameras = distinct(&items, |item| &item.camera);
    let locations = distinct(&items, |item| &item.location);

    let text = casefold(query.text.trim());
    let album = casefold(query.album.trim());
    let (camera, location) = (query.camera.trim(), query.location.trim());
    let (from, to) = (query.date_from.trim(), query.date_to.trim());
    items.retain(|item| {
        let holds = |value: &str, wanted: &str| casefold(value).contains(wanted);
        // ISO and EXIF dates start with the day; EXIF writes it with colons.
        let day = item
            .date
            .get(..10)
            .map(|day| day.replace(':', "-"))
            .filter(|day| parse_instant(day).is_some());
        (text.is_empty()
            || holds(&item.name, &text)
            || holds(&item.album, &text)
            || holds(&item.date, &text))
            && (query.media_type.is_empty() || item.video == (query.media_type == "video"))
            && (album.is_empty() || holds(&item.album, &album))
            && (camera.is_empty() || item.camera == camera)
            && (location.is_empty() || item.location == location)
            && (from.is_empty() || day.as_deref().is_some_and(|day| day >= from))
            && (to.is_empty() || day.as_deref().is_some_and(|day| day <= to))
    });
    // The rows come ordered by id, which a stable sort keeps among equals.
    match query.sort.as_str() {
        "date_asc" => items.sort_by_cached_key(|item| date_key(&item.date)),
        "name_asc" => items.sort_by(|left, right| left.name.cmp(&right.name)),
        "name_desc" => items.sort_by(|left, right| right.name.cmp(&left.name)),
        "size_asc" => items.sort_by_key(|item| item.size_bytes),
        "size_desc" => items.sort_by_key(|item| std::cmp::Reverse(item.size_bytes)),
        _ => items.sort_by_cached_key(|item| std::cmp::Reverse(date_key(&item.date))),
    }

    let total = items.len();
    let page = query.page.clamp(1, total.div_ceil(PAGE_SIZE).max(1));
    let managed = ManagedRoots::new(&configured, &root, &["vault"]);
    let items = items
        .into_iter()
        .skip((page - 1) * PAGE_SIZE)
        .take(PAGE_SIZE)
        .map(|item| photo_with_file(item, &managed))
        .collect();
    Ok(PhotoData {
        items,
        total,
        page,
        cameras,
        locations,
    })
}

/// One catalog item by its row id, for a detail screen opened from another view.
pub fn read_photo(root: &Path, id: i64) -> Result<PhotoItem, DashboardError> {
    let (configured, root, connection) = open_index(root)?;
    let item = read_row(&connection, id)
        .map_err(|_| DashboardError::IndexUnreadable)?
        .ok_or(DashboardError::IndexUnreadable)?;
    drop(connection);
    let managed = ManagedRoots::new(&configured, &root, &["vault"]);
    Ok(photo_with_file(item, &managed))
}

fn photo_with_file(item: PhotoItem, managed: &ManagedRoots) -> PhotoItem {
    PhotoItem {
        file: managed
            .allowed_path(Some(&item.path))
            .filter(|path| path.is_file())
            .and_then(|path| lexical_path(&path)),
        ..item
    }
}

// The index mixes ISO, SQLite's `date time` and EXIF's `YYYY:MM:DD time`, so their text does not
// order them. A time without a zone counts as UTC, which SQLite's import date is.
fn date_key(value: &str) -> Option<i64> {
    let (day, time) = match value.split_once(['T', ' ']) {
        Some((day, time)) => (day, Some(time)),
        None => (value, None),
    };
    let mut iso = day.replace(':', "-");
    if let Some(time) = time {
        let zoned = time.ends_with('Z') || time.contains(['+', '-']);
        let zone = if zoned { "" } else { "Z" };
        iso = format!("{iso}T{time}{zone}");
    }
    parse_instant(&iso).map(|(instant, _)| instant)
}

fn photo_columns(connection: &Connection) -> rusqlite::Result<String> {
    // Indexes written before the metadata columns existed have neither camera nor location.
    let mut columns = connection.prepare("SELECT name FROM pragma_table_info('photo_items')")?;
    let columns: Vec<String> = columns
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let optional = |name: &str| {
        if columns.iter().any(|column| column == name) {
            format!("TRIM(CAST({name} AS TEXT))")
        } else {
            "NULL".to_owned()
        }
    };
    Ok(format!(
        "SELECT id, CAST(filename AS TEXT), CAST(media_type AS TEXT),
                CAST(COALESCE(NULLIF(creation_date, ''), NULLIF(google_metadata_date, ''),
                              NULLIF(exif_date, ''), imported_at) AS TEXT),
                file_size, CAST(mime_type AS TEXT), width, height, CAST(album AS TEXT),
                {}, {}, CAST(path AS TEXT)
         FROM photo_items",
        optional("camera"),
        optional("location"),
    ))
}

fn photo_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<PhotoItem> {
    let text = |index: usize| -> rusqlite::Result<String> {
        Ok(row.get::<_, Option<String>>(index)?.unwrap_or_default())
    };
    let number = |index: usize| -> rusqlite::Result<i64> {
        Ok(row.get::<_, Option<i64>>(index)?.unwrap_or(0))
    };
    Ok(PhotoItem {
        id: row.get(0)?,
        name: text(1)?,
        video: text(2)?.trim().eq_ignore_ascii_case("video"),
        date: text(3)?,
        size_bytes: number(4)?,
        mime_type: text(5)?,
        width: number(6)?,
        height: number(7)?,
        album: text(8)?,
        camera: text(9)?,
        location: text(10)?,
        path: text(11)?,
        file: None,
    })
}

fn read_rows(connection: &Connection) -> rusqlite::Result<Vec<PhotoItem>> {
    let sql = format!("{} ORDER BY id", photo_columns(connection)?);
    let mut statement = connection.prepare(&sql)?;
    let rows = statement.query_map([], photo_from_row)?;
    rows.collect()
}

fn read_row(connection: &Connection, id: i64) -> rusqlite::Result<Option<PhotoItem>> {
    let sql = format!("{} WHERE id = ?1", photo_columns(connection)?);
    let mut statement = connection.prepare(&sql)?;
    statement.query_row([id], photo_from_row).optional()
}

fn distinct(items: &[PhotoItem], value: fn(&PhotoItem) -> &String) -> Vec<String> {
    let mut values: Vec<String> = items
        .iter()
        .map(value)
        .filter(|value| !value.is_empty())
        .cloned()
        .collect();
    values.sort_by_cached_key(|value| (casefold(value), value.clone()));
    values.dedup();
    values
}

/// The picture at most `side` pixels wide and tall, upright. `None` for videos, formats that are
/// not decoded here, damaged files and pictures over the pixel limit.
pub fn read_preview(path: &Path, side: u32) -> Option<Preview> {
    if !has_extension(path, &IMAGE_EXTENSIONS) {
        return None;
    }
    let mut decoder = ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    // `thumbnail` would enlarge a picture that is already small.
    if image.width() > side || image.height() > side {
        image = image.thumbnail(side, side);
    }
    let image = image.into_rgba8();
    Some(Preview {
        width: image.width() as usize,
        height: image.height() as usize,
        rgba: image.into_raw(),
    })
}

fn casefold(value: &str) -> String {
    value.case_fold().collect()
}
