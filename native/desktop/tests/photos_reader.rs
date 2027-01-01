use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::dashboard::DashboardError;
use lvault_desktop::photos::{
    PAGE_SIZE, PhotoQuery, is_media, read_photo, read_photos, read_preview,
};
use rusqlite::{Connection, params};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lvault-photos-{}-{id}", std::process::id()));
        std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
        std::fs::create_dir_all(root.join("vault")).expect("create vault folder");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    // The columns of `db.py` that the screen reads, without the later metadata ones.
    fn index(&self) -> Connection {
        let connection =
            Connection::open(self.0.join("db/localvault.sqlite")).expect("create synthetic index");
        connection
            .execute_batch(
                "CREATE TABLE photo_items (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, filename TEXT, path TEXT NOT NULL,
                     creation_date TEXT, exif_date TEXT, google_metadata_date TEXT,
                     file_size INTEGER, mime_type TEXT, width INTEGER, height INTEGER,
                     album TEXT, media_type TEXT,
                     imported_at TEXT NOT NULL DEFAULT '2020-01-01 00:00:00'
                 );",
            )
            .expect("create synthetic schema");
        connection
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn add(index: &Connection, name: &str, date: Option<&str>, size: i64, kind: &str, path: &Path) {
    index
        .execute(
            "INSERT INTO photo_items (filename, creation_date, file_size, media_type, path, album)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Férias')",
            params![name, date, size, kind, path.to_string_lossy()],
        )
        .expect("insert synthetic item");
}

fn names(root: &Path, query: PhotoQuery) -> Vec<String> {
    let data = read_photos(root, &query).expect("read synthetic photos");
    data.items.into_iter().map(|item| item.name).collect()
}

fn library() -> TestRoot {
    let root = TestRoot::new();
    let index = root.index();
    let missing = root.path().join("vault/ausente");
    add(
        &index,
        "a.jpg",
        Some("2026-01-05T08:00:00+00:00"),
        30,
        "photo",
        &missing,
    );
    add(
        &index,
        "b.mp4",
        Some("2026-01-31 23:00:00"),
        10,
        "video",
        &missing,
    );
    add(&index, "c.jpg", None, 20, "photo", &missing);
    root
}

#[test]
fn items_are_ordered_by_the_first_recorded_date_or_by_the_chosen_sort() {
    let root = library();
    let by = |sort: &str| {
        names(
            root.path(),
            PhotoQuery {
                sort: sort.to_owned(),
                ..PhotoQuery::default()
            },
        )
    };

    // `c.jpg` has only its import date.
    assert_eq!(by(""), ["b.mp4", "a.jpg", "c.jpg"]);
    assert_eq!(by("date_asc"), ["c.jpg", "a.jpg", "b.mp4"]);
    assert_eq!(by("name_desc"), ["c.jpg", "b.mp4", "a.jpg"]);
    assert_eq!(by("size_desc"), ["a.jpg", "c.jpg", "b.mp4"]);
    assert_eq!(by("size_asc"), ["b.mp4", "c.jpg", "a.jpg"]);
}

#[test]
fn mixed_date_forms_of_the_same_day_are_ordered_by_instant() {
    let root = TestRoot::new();
    let index = root.index();
    let missing = root.path().join("vault/ausente");
    for (name, date) in [
        ("offset.jpg", "2026-03-10T21:00:00-03:00"),
        ("space.jpg", "2026-03-10 23:00:00"),
        ("exif.jpg", "2026:03:10 10:00:00"),
        ("naive.jpg", "2026-03-10T12:00:00"),
        ("iso.jpg", "2026-03-10T08:00:00+00:00"),
    ] {
        add(&index, name, Some(date), 1, "photo", &missing);
    }
    let by = |sort: &str| {
        names(
            root.path(),
            PhotoQuery {
                sort: sort.to_owned(),
                ..PhotoQuery::default()
            },
        )
    };

    let oldest_first = [
        "iso.jpg",
        "exif.jpg",
        "naive.jpg",
        "space.jpg",
        "offset.jpg",
    ];
    assert_eq!(by("date_asc"), oldest_first);
    let mut newest_first = oldest_first;
    newest_first.reverse();
    assert_eq!(by(""), newest_first);
    // Every one of them was written on that day, whatever the separators.
    let one_day = PhotoQuery {
        date_from: "2026-03-10".to_owned(),
        date_to: "2026-03-10".to_owned(),
        ..PhotoQuery::default()
    };
    assert_eq!(names(root.path(), one_day).len(), 5);
}

#[test]
fn the_filters_combine_and_the_last_day_is_included_in_both_date_forms() {
    let root = library();
    let only = |query: PhotoQuery| names(root.path(), query);

    assert_eq!(
        only(PhotoQuery {
            media_type: "video".to_owned(),
            ..PhotoQuery::default()
        }),
        ["b.mp4"]
    );
    assert_eq!(
        only(PhotoQuery {
            text: "A.JPG".to_owned(),
            album: "FÉRIAS".to_owned(),
            ..PhotoQuery::default()
        }),
        ["a.jpg"]
    );
    assert_eq!(
        only(PhotoQuery {
            date_from: "2026-01-05".to_owned(),
            date_to: "2026-01-05".to_owned(),
            ..PhotoQuery::default()
        }),
        ["a.jpg"]
    );
}

#[test]
fn an_index_without_metadata_columns_is_read_and_one_with_them_filters_by_camera() {
    let root = library();
    let data = read_photos(root.path(), &PhotoQuery::default()).expect("read old index");
    assert!(data.cameras.is_empty() && data.locations.is_empty());

    let index = Connection::open(root.path().join("db/localvault.sqlite")).expect("open index");
    index
        .execute_batch(
            "ALTER TABLE photo_items ADD COLUMN camera TEXT;
             ALTER TABLE photo_items ADD COLUMN location TEXT;
             UPDATE photo_items SET camera = 'Canon', location = '-23.5, -46.6' WHERE id = 1;",
        )
        .expect("add metadata columns");
    let query = PhotoQuery {
        camera: "Canon".to_owned(),
        ..PhotoQuery::default()
    };
    let data = read_photos(root.path(), &query).expect("filter by camera");

    assert_eq!(data.cameras, ["Canon"]);
    assert_eq!(data.locations, ["-23.5, -46.6"]);
    assert_eq!(data.total, 1);
    assert_eq!(data.items[0].name, "a.jpg");
}

#[test]
fn only_a_file_inside_the_vault_is_offered() {
    let root = TestRoot::new();
    let index = root.index();
    let inside = root.path().join("vault/dentro.jpg");
    let outside = root.path().join("fora.jpg");
    std::fs::write(&inside, b"x").expect("write synthetic file");
    std::fs::write(&outside, b"x").expect("write synthetic file");
    add(&index, "dentro.jpg", None, 1, "photo", &inside);
    add(&index, "fora.jpg", None, 1, "photo", &outside);
    add(
        &index,
        "escape.jpg",
        None,
        1,
        "photo",
        &root.path().join("vault/../fora.jpg"),
    );

    let data = read_photos(root.path(), &PhotoQuery::default()).expect("read synthetic photos");
    let offered: Vec<_> = data.items.iter().map(|item| item.file.is_some()).collect();

    assert_eq!(offered, [true, false, false]);
}

#[test]
fn one_item_is_read_by_id_with_the_same_file_containment() {
    let root = TestRoot::new();
    let index = root.index();
    let inside = root.path().join("vault/dentro.jpg");
    let outside = root.path().join("fora.jpg");
    std::fs::write(&inside, b"x").expect("write synthetic file");
    std::fs::write(&outside, b"x").expect("write synthetic file");
    add(&index, "dentro.jpg", None, 1, "photo", &inside);
    add(&index, "fora.jpg", None, 1, "photo", &outside);

    let item = read_photo(root.path(), 1).expect("read the indexed item");
    assert_eq!((item.id, item.name.as_str()), (1, "dentro.jpg"));
    let file = item.file.expect("file inside the vault");
    assert_eq!(
        std::fs::canonicalize(&file).expect("resolve the offered file"),
        std::fs::canonicalize(&inside).expect("resolve the written file")
    );
    let missing = read_photo(root.path(), 999).expect_err("missing row");
    assert_eq!(missing, DashboardError::IndexUnreadable);
    let outside_item = read_photo(root.path(), 2).expect("read item outside vault");
    assert!(outside_item.file.is_none());
}

#[test]
fn a_single_item_read_accepts_an_index_without_metadata_columns() {
    let root = TestRoot::new();
    let inside = root.path().join("vault/antiga.jpg");
    std::fs::write(&inside, b"x").expect("write synthetic file");
    let connection =
        Connection::open(root.path().join("db/localvault.sqlite")).expect("open synthetic index");
    connection
        .execute_batch(
            "CREATE TABLE photo_items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT, filename TEXT, path TEXT NOT NULL,
                 creation_date TEXT, exif_date TEXT, google_metadata_date TEXT,
                 file_size INTEGER, mime_type TEXT, width INTEGER, height INTEGER,
                 album TEXT, media_type TEXT,
                 imported_at TEXT NOT NULL DEFAULT '2020-01-01 00:00:00'
             );",
        )
        .expect("create legacy schema");
    add(&connection, "antiga.jpg", None, 1, "photo", &inside);

    let item = read_photo(root.path(), 1).expect("read the legacy item");
    assert_eq!(item.name, "antiga.jpg");
    assert!(item.camera.is_empty() && item.location.is_empty());
    assert!(item.file.is_some());
}

#[test]
fn a_page_past_the_end_shows_the_last_one() {
    let root = TestRoot::new();
    let index = root.index();
    for number in 0..PAGE_SIZE + 1 {
        add(
            &index,
            &format!("{number:03}.jpg"),
            None,
            1,
            "photo",
            root.path(),
        );
    }
    let query = PhotoQuery {
        page: 9,
        ..PhotoQuery::default()
    };
    let data = read_photos(root.path(), &query).expect("read synthetic photos");

    assert_eq!(
        (data.page, data.total, data.items.len()),
        (2, PAGE_SIZE + 1, 1)
    );
}

#[test]
fn only_photo_and_video_names_may_be_handed_to_another_application() {
    assert!(is_media(Path::new("C:/cofre/video.MP4")));
    for name in ["foto.jpg.exe", "atalho.lnk", "script.bat", "sem-extensao"] {
        assert!(!is_media(Path::new(name)), "{name}");
    }
}

#[test]
fn previews_are_bounded_and_never_enlarge() {
    let root = TestRoot::new();
    let large = root.path().join("vault/larga.jpg");
    image::RgbImage::new(400, 200)
        .save(&large)
        .expect("write synthetic picture");
    let small = root.path().join("vault/pequena.png");
    image::RgbaImage::new(3, 2)
        .save(&small)
        .expect("write synthetic picture");

    let preview = read_preview(&large, 100).expect("decode the JPEG");
    assert_eq!((preview.width, preview.height), (100, 50));
    assert_eq!(preview.rgba.len(), 100 * 50 * 4);
    let preview = read_preview(&small, 100).expect("decode the PNG");
    assert_eq!((preview.width, preview.height), (3, 2));
}

#[test]
fn damaged_and_unsupported_files_have_no_preview() {
    let root = TestRoot::new();
    for name in ["quebrada.jpg", "video.mp4", "foto.heic"] {
        let path = root.path().join("vault").join(name);
        std::fs::write(&path, b"nao e uma imagem").expect("write synthetic file");
        assert_eq!(read_preview(&path, 100), None, "{name}");
    }
}
