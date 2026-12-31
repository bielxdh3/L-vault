use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use lvault_desktop::gmail::{
    BODY_LIMIT, BodyGap, FILE_LIMIT, GmailMessage, GmailQuery, PAGE_SIZE, read_gmail,
    read_gmail_message,
};
use rusqlite::{Connection, params};

static NEXT_TEMP_DIR: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let id = NEXT_TEMP_DIR.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("lvault-gmail-{}-{id}", std::process::id()));
        std::fs::create_dir_all(root.join("db")).expect("create disposable test root");
        std::fs::create_dir_all(root.join("vault")).expect("create vault folder");
        Self(root)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    // Returns the path as the index records it.
    fn file(&self, name: &str, content: &[u8]) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, content).expect("write synthetic file");
        path.to_string_lossy().into_owned()
    }

    // The columns of `db.py` that the Gmail screen reads.
    fn index(&self) -> Connection {
        let connection =
            Connection::open(self.0.join("db/localvault.sqlite")).expect("create synthetic index");
        connection
            .execute_batch(
                "CREATE TABLE gmail_messages (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, subject TEXT, sender TEXT,
                     recipients TEXT, cc TEXT, message_date TEXT, snippet TEXT, eml_path TEXT
                 );
                 CREATE TABLE gmail_attachments (
                     id INTEGER PRIMARY KEY AUTOINCREMENT, gmail_message_id INTEGER,
                     filename TEXT, path TEXT, size INTEGER, mime_type TEXT
                 );
                 CREATE TABLE gmail_bodies (
                     gmail_message_id INTEGER PRIMARY KEY, body_text TEXT, body_html_path TEXT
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

fn add(index: &Connection, sender: &str, subject: &str, date: &str, eml: Option<&str>) -> i64 {
    index
        .execute(
            "INSERT INTO gmail_messages (sender, subject, message_date, eml_path, snippet)
             VALUES (?1, ?2, ?3, ?4, 'Fish &amp; chips &#39;hoje&#39;')",
            params![sender, subject, date, eml],
        )
        .expect("insert synthetic message");
    index.last_insert_rowid()
}

fn subjects(root: &Path, query: GmailQuery) -> Vec<String> {
    let data = read_gmail(root, &query).expect("read synthetic mail");
    data.items.into_iter().map(|item| item.subject).collect()
}

#[test]
fn messages_are_ordered_and_filtered_by_their_parsed_date() {
    let root = TestRoot::new();
    let index = root.index();
    // As text these sort "Tue" > "Fri"; as dates the Friday one is newer.
    add(
        &index,
        "a@example.invalid",
        "antiga",
        "Tue, 6 Jan 2026 10:00:00 -0300",
        None,
    );
    add(
        &index,
        "b@example.invalid",
        "nova",
        "Fri, 6 Feb 2026 10:00:00 -0300",
        None,
    );
    add(&index, "c@example.invalid", "sem data", "", None);

    let all = GmailQuery::default();
    assert_eq!(subjects(root.path(), all), ["nova", "antiga", "sem data"]);

    let january = GmailQuery {
        date_from: "2026-01-01".to_owned(),
        date_to: "2026-01-31".to_owned(),
        ..GmailQuery::default()
    };
    assert_eq!(subjects(root.path(), january), ["antiga"]);
}

#[test]
fn a_date_header_without_a_known_zone_is_still_ordered_and_filtered() {
    let root = TestRoot::new();
    let index = root.index();
    for (subject, date) in [
        ("menos zero", "Mon, 02 Feb 2026 02:40:00 -0000"),
        ("sem fuso", "Mon, 02 Feb 2026 03:40:00"),
        ("nome desconhecido", "Mon, 02 Feb 2026 04:40:00 BRT"),
        ("iso sem fuso", "2026-02-02T05:40:00"),
        ("com fuso", "Sun, 01 Feb 2026 10:00:00 +0000"),
    ] {
        add(&index, "a@example.invalid", subject, date, None);
    }
    add(&index, "b@example.invalid", "sem data", "", None);

    assert_eq!(
        subjects(root.path(), GmailQuery::default()),
        [
            "iso sem fuso",
            "nome desconhecido",
            "sem fuso",
            "menos zero",
            "com fuso",
            "sem data"
        ]
    );
    let written_day = GmailQuery {
        date_from: "2026-02-02".to_owned(),
        date_to: "2026-02-02".to_owned(),
        ..GmailQuery::default()
    };
    assert_eq!(
        subjects(root.path(), written_day),
        [
            "iso sem fuso",
            "nome desconhecido",
            "sem fuso",
            "menos zero"
        ]
    );
}

#[test]
fn text_sender_and_attachment_filters_narrow_the_list() {
    let root = TestRoot::new();
    let index = root.index();
    let with = add(&index, "Ana <ana@example.invalid>", "Orçamento", "", None);
    add(&index, "Bia <bia@example.invalid>", "Viagem", "", None);
    index
        .execute(
            "INSERT INTO gmail_attachments (gmail_message_id, filename) VALUES (?1, 'a.pdf')",
            [with],
        )
        .expect("insert synthetic attachment");

    let by = |text: &str, sender: &str, with_attachments| GmailQuery {
        text: text.to_owned(),
        sender: sender.to_owned(),
        with_attachments,
        ..GmailQuery::default()
    };
    assert_eq!(subjects(root.path(), by("ORÇA", "", false)), ["Orçamento"]);
    assert_eq!(subjects(root.path(), by("", "bia@", false)), ["Viagem"]);
    assert_eq!(subjects(root.path(), by("", "", true)), ["Orçamento"]);
    // The snippet's entities are decoded, and searched as shown.
    assert_eq!(
        subjects(root.path(), by("fish & chips 'hoje'", "", false)).len(),
        2
    );
    let data = read_gmail(root.path(), &by("", "ana", false)).expect("read synthetic mail");
    assert_eq!(data.items[0].sender, "Ana <ana@example.invalid>");
    assert_eq!(data.items[0].snippet, "Fish & chips 'hoje'");
    assert_eq!(data.items[0].attachments, 1);
}

#[test]
fn the_list_exposes_the_stored_path_only_when_the_index_has_one() {
    let root = TestRoot::new();
    let index = root.index();
    let eml = root.file("vault/guardado.eml", b"Subject: x\r\n\r\ncorpo\r\n");
    add(&index, "a@example.invalid", "com arquivo", "", Some(&eml));
    add(&index, "b@example.invalid", "sem arquivo", "", None);
    add(&index, "c@example.invalid", "caminho vazio", "", Some(""));

    let data = read_gmail(root.path(), &GmailQuery::default()).expect("read synthetic mail");
    let item = |subject: &str| {
        data.items
            .iter()
            .find(|item| item.subject == subject)
            .unwrap_or_else(|| panic!("missing {subject}"))
    };

    let stored = item("com arquivo");
    assert_eq!(stored.path.as_deref(), Some(eml.as_str()));
    assert!(stored.exists);
    assert_eq!(item("sem arquivo").path, None);
    assert_eq!(item("caminho vazio").path, None);
}

#[test]
fn the_list_is_paged_and_a_page_past_the_end_shows_the_last() {
    let root = TestRoot::new();
    let index = root.index();
    for number in 0..PAGE_SIZE + 1 {
        add(&index, "a@example.invalid", &number.to_string(), "", None);
    }

    let data = read_gmail(
        root.path(),
        &GmailQuery {
            page: 9,
            ..GmailQuery::default()
        },
    )
    .expect("read synthetic mail");

    assert_eq!(
        (data.page, data.total, data.items.len()),
        (2, PAGE_SIZE + 1, 1)
    );
}

#[test]
fn a_message_without_a_stored_body_is_read_from_its_file() {
    let root = TestRoot::new();
    let index = root.index();
    let eml = root.file(
        "vault/takeout.eml",
        b"From: a@example.invalid\r\nSubject: oi\r\nMIME-Version: 1.0\r\n\
          Content-Type: text/plain; charset=iso-8859-1\r\n\
          Content-Transfer-Encoding: quoted-printable\r\n\r\nOl=E1, tudo bem?\r\n",
    );
    let id = add(&index, "a@example.invalid", "oi", "", Some(&eml));

    let message = read_gmail_message(root.path(), id).expect("read synthetic message");

    assert_eq!(
        message.body.as_deref().map(str::trim),
        Some("Olá, tudo bem?")
    );
    assert!(message.file.is_some());
    assert!(!message.body_cut);
}

#[test]
fn an_html_body_is_shown_as_text_without_markup_or_scripts() {
    let root = TestRoot::new();
    let index = root.index();
    let html = root.file(
        "vault/body.html",
        b"<html><head><style>p{color:red}</style></head><body><p>Ol&aacute;</p>\
          <script>steal()</script><img src=\"http://tracker.invalid/x\"></body></html>",
    );
    let id = add(&index, "a@example.invalid", "html", "", None);
    index
        .execute(
            "INSERT INTO gmail_bodies VALUES (?1, '', ?2)",
            params![id, html],
        )
        .expect("insert synthetic body");

    let body = read_gmail_message(root.path(), id)
        .expect("read synthetic message")
        .body
        .expect("a body");

    assert!(body.contains("Olá"), "{body}");
    for hidden in ["<", "steal", "color", "tracker"] {
        assert!(!body.contains(hidden), "{hidden} in {body}");
    }
}

#[test]
fn a_blank_html_body_falls_back_to_the_archived_file() {
    let root = TestRoot::new();
    let index = root.index();
    let html = root.file("vault/blank.html", b" \r\n");
    let eml = root.file(
        "vault/blank.eml",
        b"From: a@example.invalid\r\nSubject: oi\r\n\r\ntexto do arquivo\r\n",
    );
    let id = add(&index, "a@example.invalid", "oi", "", Some(&eml));
    index
        .execute(
            "INSERT INTO gmail_bodies VALUES (?1, NULL, ?2)",
            params![id, html],
        )
        .expect("insert synthetic body");

    let message = read_gmail_message(root.path(), id).expect("read synthetic message");

    assert_eq!(
        message.body.as_deref().map(str::trim),
        Some("texto do arquivo")
    );
}

#[test]
fn files_outside_the_vault_are_neither_read_nor_offered() {
    let root = TestRoot::new();
    let index = root.index();
    let outside = root.file("outside.eml", b"Subject: x\r\n\r\nsegredo\r\n");
    let id = add(&index, "a@example.invalid", "fora", "", Some(&outside));
    index
        .execute(
            "INSERT INTO gmail_bodies VALUES (?1, NULL, ?2)",
            params![id, outside],
        )
        .expect("insert synthetic body");
    index
        .execute(
            "INSERT INTO gmail_attachments (gmail_message_id, filename, path)
             VALUES (?1, 'x.txt', ?2)",
            params![id, outside],
        )
        .expect("insert synthetic attachment");

    let message = read_gmail_message(root.path(), id).expect("read synthetic message");

    assert_eq!(message.body, None);
    assert_eq!(message.file, None);
    assert_eq!(message.attachments[0].name, "x.txt");
    assert_eq!(message.attachments[0].file, None);
    let list = read_gmail(root.path(), &GmailQuery::default()).expect("read synthetic mail");
    assert!(!list.items[0].exists);
}

#[test]
fn a_huge_body_is_cut_for_the_screen() {
    let root = TestRoot::new();
    let index = root.index();
    let id = add(&index, "a@example.invalid", "grande", "", None);
    index
        .execute(
            "INSERT INTO gmail_bodies VALUES (?1, ?2, NULL)",
            params![id, "á".repeat(BODY_LIMIT + 1)],
        )
        .expect("insert synthetic body");

    let message = read_gmail_message(root.path(), id).expect("read synthetic message");

    assert!(message.body_cut);
    assert_eq!(
        message.body.map(|body| body.chars().count()),
        Some(BODY_LIMIT)
    );
}

// Pads `content` with text lines up to `length` bytes.
fn padded(content: &str, length: u64) -> Vec<u8> {
    let mut bytes = content.as_bytes().to_vec();
    let line = b"0123456789012345678901234567890123456789012345678901234567890\r\n";
    while (bytes.len() as u64) < length {
        bytes.extend_from_slice(line);
    }
    bytes.truncate(length as usize);
    bytes
}

fn read_with(eml: Option<&[u8]>, html: Option<&[u8]>) -> GmailMessage {
    let root = TestRoot::new();
    let index = root.index();
    let eml = eml.map(|content| root.file("vault/m.eml", content));
    let id = add(&index, "a@example.invalid", "oi", "", eml.as_deref());
    if let Some(content) = html {
        let path = root.file("vault/m.html", content);
        index
            .execute(
                "INSERT INTO gmail_bodies VALUES (?1, NULL, ?2)",
                params![id, path],
            )
            .expect("insert synthetic body");
    }
    read_gmail_message(root.path(), id).expect("read synthetic message")
}

const ATTACHMENT_THEN_TEXT: &str = "MIME-Version: 1.0\r\n\
    Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\n\
    Content-Type: application/octet-stream\r\n\
    Content-Disposition: attachment; filename=a.bin\r\n\r\n";

#[test]
fn text_past_the_file_limit_is_not_reported_as_no_text() {
    let mut eml = padded(ATTACHMENT_THEN_TEXT, FILE_LIMIT);
    eml.extend_from_slice(b"\r\n--b\r\nContent-Type: text/plain\r\n\r\nfim\r\n--b--\r\n");

    let message = read_with(Some(&eml), None);

    assert_eq!(message.gap, Some(BodyGap::Cut));
    assert!(message.file.is_some());
}

#[test]
fn a_body_from_a_cut_file_is_marked_as_possibly_partial() {
    let eml = padded(
        "MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\ncomeco\r\n--b\r\n\
         Content-Type: application/octet-stream\r\n\
         Content-Disposition: attachment; filename=a.bin\r\n\r\n",
        FILE_LIMIT + 1,
    );
    let message = read_with(Some(&eml), None);
    assert_eq!(message.body.as_deref().map(str::trim), Some("comeco"));
    assert_eq!(message.gap, Some(BodyGap::Cut));

    let html = padded("<p>comeco</p><!--", FILE_LIMIT + 1);
    let message = read_with(None, Some(&html));
    assert_eq!(message.gap, Some(BodyGap::Cut));
}

#[test]
fn a_file_of_exactly_the_limit_is_whole() {
    let eml = padded("Subject: oi\r\n\r\n", FILE_LIMIT);

    let message = read_with(Some(&eml), None);

    assert!(message.body.is_some());
    assert_eq!(message.gap, None);
}

// Holds the file so that no one else can open it, as another program may on Windows.
#[cfg(windows)]
fn lock(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt as _;
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(path)
        .expect("lock synthetic file")
}

#[cfg(windows)]
#[test]
fn an_unreadable_file_is_not_reported_as_no_text() {
    let root = TestRoot::new();
    let index = root.index();
    let eml = root.file("vault/m.eml", b"Subject: oi\r\n\r\ntexto\r\n");
    let html = root.file("vault/m.html", b"<p>html</p>");
    let id = add(&index, "a@example.invalid", "oi", "", Some(&eml));
    index
        .execute(
            "INSERT INTO gmail_bodies VALUES (?1, NULL, ?2)",
            params![id, html],
        )
        .expect("insert synthetic body");
    let read = || read_gmail_message(root.path(), id).expect("read synthetic message");

    let held_html = lock(Path::new(&html));
    // The whole `.eml` answers for the HTML that could not be read.
    let message = read();
    assert_eq!(message.body.as_deref().map(str::trim), Some("texto"));
    assert_eq!(message.gap, None);

    let _held_eml = lock(Path::new(&eml));
    let message = read();
    assert_eq!((message.body, message.gap), (None, Some(BodyGap::Unread)));

    drop(held_html);
    // The HTML is shown, and it is whole.
    let message = read();
    assert_eq!(message.body.as_deref().map(str::trim), Some("html"));
    assert_eq!(message.gap, None);
}

#[test]
fn reading_leaves_the_index_unchanged() {
    let root = TestRoot::new();
    let index = root.index();
    let id = add(&index, "a@example.invalid", "oi", "", None);
    drop(index);
    let database = root.path().join("db/localvault.sqlite");
    let before = std::fs::read(&database).expect("read index");

    read_gmail(root.path(), &GmailQuery::default()).expect("read synthetic mail");
    read_gmail_message(root.path(), id).expect("read synthetic message");

    assert_eq!(std::fs::read(database).expect("read index"), before);
}
