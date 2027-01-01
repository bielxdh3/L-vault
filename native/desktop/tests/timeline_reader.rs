use std::fs;
use std::path::PathBuf;

use lvault_desktop::dashboard::DashboardError;
use lvault_desktop::timeline::{
    Confidence, TimelineData, TimelineDetail, TimelineQuery, read_timeline,
};
use rusqlite::Connection;

struct Vault {
    root: PathBuf,
    index: Option<Connection>,
}

impl Vault {
    fn new(name: &str) -> Self {
        Self::with_photo_columns(name, ", location TEXT")
    }

    fn with_photo_columns(name: &str, extra: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("lvault-timeline-{name}-{}", std::process::id()));
        fs::create_dir_all(root.join("db")).expect("create database directory");
        let index = Connection::open(root.join("db/localvault.sqlite")).expect("create index");
        index
            .execute_batch(&format!(
                "CREATE TABLE gmail_messages (id INTEGER PRIMARY KEY, gmail_id TEXT, subject TEXT,
                     sender TEXT, recipients TEXT, cc TEXT, bcc TEXT, message_date TEXT,
                     raw_sha256 TEXT);
                 CREATE TABLE photo_items (id INTEGER PRIMARY KEY, filename TEXT, media_type TEXT,
                     creation_date TEXT, exif_date TEXT, google_metadata_date TEXT,
                     sha256 TEXT{extra});"
            ))
            .expect("create synthetic schema");
        Self {
            root,
            index: Some(index),
        }
    }

    fn sql(&self, sql: &str) {
        self.index
            .as_ref()
            .expect("synthetic index is open")
            .execute_batch(sql)
            .expect("insert synthetic rows");
    }

    fn read(&self, query: &TimelineQuery) -> TimelineData {
        read_timeline(&self.root, query).expect("read the timeline")
    }

    fn titles(&self, query: TimelineQuery) -> Vec<String> {
        self.read(&query)
            .items
            .into_iter()
            .map(|item| item.title)
            .collect()
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        drop(self.index.take());
        let _ = fs::remove_dir_all(&self.root);
    }
}

// Three e-mails, a photo stored twice, a video and a file without any usable date.
fn mixed_vault(name: &str) -> Vault {
    let vault = Vault::new(name);
    let hash = "a".repeat(64);
    vault.sql(&format!(
        "INSERT INTO gmail_messages (gmail_id, subject, sender, recipients, message_date)
         VALUES ('m1', 'Early mail', '\"Silva, Ana\" <ana@example.invalid>',
                     'bob@example.invalid (Bob), Carol <carol@example.invalid>',
                     'Wed, 01 Feb 2023 23:30:00 -0300'),
                ('m2', NULL, 'dora@example.invalid', NULL, 'not a date'),
                ('m3', 'Quoted local note', 'Alice <\"first  last\"@example.invalid>',
                     '\"bare local\"@example.invalid', 'Thu, 02 Feb 2023 03:00:00 +0000');
         INSERT INTO photo_items (filename, media_type, google_metadata_date, exif_date,
                                  creation_date, sha256, location)
         VALUES ('copy-a.jpg', 'photo', '2024-01-01', NULL, NULL, '{hash}', 'Recife'),
                ('copy-b.jpg', 'photo', NULL, '2024:01:03 10:00:00', NULL, '{hash}', NULL),
                ('clip.mp4', 'video', NULL, NULL, '2023:02:01 08:00:00', NULL, NULL);"
    ));
    vault
}

#[test]
fn events_are_ordered_by_instant_with_undated_ones_last() {
    let vault = mixed_vault("order");
    let data = vault.read(&TimelineQuery::default());

    let titles: Vec<_> = data.items.iter().map(|item| item.title.as_str()).collect();
    // 23:30 -0300 on 1 February is 2 February in UTC, after the video's date.
    assert_eq!(
        titles,
        [
            "clip.mp4",
            "Early mail",
            "Quoted local note",
            "copy-a.jpg",
            "(Sem assunto)"
        ]
    );
    assert_eq!(data.total, 5);
    assert_eq!(data.sources, ["gmail", "photos"]);
    assert_eq!(data.media_types, ["email", "photo", "video"]);
    assert!(data.location_available);
    let detail = |title: &str| {
        data.items
            .iter()
            .find(|item| item.title == title)
            .and_then(|item| item.detail)
    };
    assert_eq!(detail("Early mail"), Some(TimelineDetail::Gmail(1)));
    assert_eq!(detail("(Sem assunto)"), Some(TimelineDetail::Gmail(2)));
    assert_eq!(detail("copy-a.jpg"), Some(TimelineDetail::Photo(1)));
    assert_eq!(detail("clip.mp4"), Some(TimelineDetail::Photo(3)));
}

#[test]
fn same_day_events_sort_by_precision_before_identity() {
    let vault = Vault::new("same-day-precision-order");
    vault.sql(
        "INSERT INTO photo_items (filename, media_type, google_metadata_date)
         VALUES ('date-only-first.jpg', 'photo', '2026-01-02'),
                ('confirmed-midnight.jpg', 'photo', '2026-01-02T00:00:00Z'),
                ('date-only-last.jpg', 'photo', '2026-01-02');",
    );

    let items = vault.read(&TimelineQuery::default()).items;
    assert_eq!(
        items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        [
            "date-only-first.jpg",
            "date-only-last.jpg",
            "confirmed-midnight.jpg"
        ]
    );
    assert_eq!(
        items
            .iter()
            .map(|item| item.timestamp.as_ref().is_some_and(|time| time.has_time))
            .collect::<Vec<_>>(),
        [false, false, true]
    );
}

#[test]
fn each_event_states_where_its_date_came_from() {
    let vault = mixed_vault("evidence");
    let items = vault.read(&TimelineQuery::default()).items;

    let video = items
        .iter()
        .find(|item| item.title == "clip.mp4")
        .and_then(|item| item.timestamp.as_ref())
        .expect("video date");
    assert_eq!(video.value, "2023-02-01");
    assert_eq!((video.field, video.source), ("creation_date", "exif"));
    assert_eq!(video.confidence, Confidence::Medium);
    assert!(!video.has_time);

    let mail = items
        .iter()
        .find(|item| item.title == "Early mail")
        .and_then(|item| item.timestamp.as_ref())
        .expect("mail date");
    assert_eq!(mail.value, "2023-02-01T23:30:00-03:00");
    assert_eq!(
        (mail.field, mail.source),
        ("message_date", "email_date_header")
    );
    assert!(mail.has_time);

    let undated = items
        .iter()
        .find(|item| item.title == "(Sem assunto)")
        .expect("undated mail");
    assert_eq!(undated.timestamp, None);
}

#[test]
fn email_date_headers_keep_attached_numeric_offsets_and_remain_filterable() {
    let vault = Vault::new("attached-email-offsets");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, message_date)
         VALUES ('negative-offset', 'Negative offset',
                 'Fri, 21 Nov 1997 09:55:06-0600'),
                ('positive-offset', 'Positive offset',
                 'Fri, 21 Nov 1997 09:55:06+0530');",
    );
    let items = vault.read(&TimelineQuery::default()).items;

    let negative = items
        .iter()
        .find(|item| item.title == "Negative offset")
        .expect("negative-offset mail");
    assert_eq!(
        negative.timestamp.as_ref().map(|date| date.value.as_str()),
        Some("1997-11-21T09:55:06-06:00")
    );
    assert_eq!(
        negative.timestamp.as_ref().map(|date| date.has_time),
        Some(true)
    );

    let positive = items
        .iter()
        .find(|item| item.title == "Positive offset")
        .expect("positive-offset mail");
    assert_eq!(
        positive.timestamp.as_ref().map(|date| date.value.as_str()),
        Some("1997-11-21T09:55:06+05:30")
    );
    assert_eq!(
        positive.timestamp.as_ref().map(|date| date.has_time),
        Some(true)
    );

    let day_filter = TimelineQuery {
        date_from: "1997-11-21".to_owned(),
        date_to: "1997-11-21".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(
        vault.titles(day_filter),
        ["Positive offset", "Negative offset"]
    );
}

#[test]
fn copies_are_one_event_represented_by_the_best_evidence() {
    let vault = mixed_vault("copies");
    let data = vault.read(&TimelineQuery::default());

    let photo = data
        .items
        .iter()
        .find(|item| item.title == "copy-a.jpg")
        .expect("photo copy group");
    assert_eq!(photo.detail, Some(TimelineDetail::Photo(1)));
    assert_eq!(photo.copies.len(), 1);
    assert_eq!(photo.copies[0].title, "copy-b.jpg");
    assert_eq!(photo.copies[0].detail, Some(TimelineDetail::Photo(2)));
    let date = photo.timestamp.as_ref().expect("photo date");
    assert_eq!(date.field, "google_metadata_date");
    assert_eq!(date.confidence, Confidence::High);
    // The other copy's own date does not bring the group back.
    let later = TimelineQuery {
        date_from: "2024-01-02".to_owned(),
        ..TimelineQuery::default()
    };
    assert!(vault.titles(later).is_empty());
}

#[test]
fn archived_email_copies_open_their_own_row_ids_not_gmail_ids() {
    let vault = Vault::new("email-copies");
    let hash = "b".repeat(64);
    vault.sql(&format!(
        "INSERT INTO gmail_messages (gmail_id, subject, sender, message_date, raw_sha256)
         VALUES ('gmail-copy-a', 'Mail with copy', 'a@example.invalid',
                 'Wed, 01 Feb 2023 10:00:00 +0000', '{hash}'),
                ('gmail-copy-b', 'Mail archived copy', 'a@example.invalid',
                 'Thu, 02 Feb 2023 10:00:00 +0000', '{hash}');"
    ));
    let items = vault.read(&TimelineQuery::default()).items;
    assert_eq!(items.len(), 1);
    let event = &items[0];
    assert_eq!(event.identity, "gmail-copy-a");
    assert_eq!(event.detail, Some(TimelineDetail::Gmail(1)));
    assert_eq!(event.copies.len(), 1);
    assert_eq!(event.copies[0].title, "Mail archived copy");
    assert_eq!(event.copies[0].detail, Some(TimelineDetail::Gmail(2)));
}

#[test]
fn filters_match_source_type_written_date_person_and_location() {
    let vault = mixed_vault("filters");
    let with = |change: fn(&mut TimelineQuery)| {
        let mut query = TimelineQuery::default();
        change(&mut query);
        vault.titles(query)
    };

    assert_eq!(
        with(|query| query.source = "gmail".into()),
        ["Early mail", "Quoted local note", "(Sem assunto)"]
    );
    assert_eq!(
        with(|query| query.media_type = "video".into()),
        ["clip.mp4"]
    );
    // The date as written, not the UTC one.
    assert_eq!(
        with(|query| {
            query.date_from = "2023-02-01".into();
            query.date_to = "2023-02-01".into();
        }),
        ["clip.mp4", "Early mail"]
    );
    for person in [
        "Silva, Ana",
        " ANA@example.invalid ",
        "bob",
        "bob@example.invalid",
        "Carol",
    ] {
        let query = TimelineQuery {
            person: person.to_owned(),
            ..TimelineQuery::default()
        };
        assert_eq!(vault.titles(query), ["Early mail"], "{person}");
    }
    assert!(with(|query| query.person = "example.invalid".into()).is_empty());
    assert_eq!(
        with(|query| query.location = "Recife".into()),
        ["copy-a.jpg"]
    );
}

#[test]
fn date_filter_uses_the_source_day_when_the_utc_heading_shows_the_next_day() {
    let vault = Vault::new("utc-heading-date-filter");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, message_date)
         VALUES ('offset-message', 'Offset message', '2026-01-01T22:00:00-03:00');",
    );

    // The visible heading is 2026-01-02 UTC, but the source date used by the filter is January 1.
    let displayed_day = TimelineQuery {
        date_from: "2026-01-02".to_owned(),
        date_to: "2026-01-02".to_owned(),
        ..TimelineQuery::default()
    };
    assert!(vault.titles(displayed_day).is_empty());

    let source_day = TimelineQuery {
        date_from: "2026-01-01".to_owned(),
        date_to: "2026-01-01".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(source_day), ["Offset message"]);
}

#[test]
fn unknown_exif_offset_without_takeout_time_uses_only_its_source_day() {
    let vault = Vault::new("unknown-exif-offset");
    vault.sql(
        "INSERT INTO photo_items (filename, media_type, google_metadata_date, exif_date,
                                 creation_date)
         VALUES ('unknown-zone.jpg', 'photo', NULL,
                 '2024-01-02T23:59:00-00:00', '2024-01-02T23:59:00-00:00'),
                ('takeout.jpg', 'photo', '2024-01-02T04:00:00Z',
                 '2024-01-02T23:59:00-00:00', '2024-01-02T04:00:00Z'),
                ('confirmed.jpg', 'photo', '2024-01-02T12:00:00Z', NULL,
                 '2024-01-02T12:00:00Z'),
                ('creation-only.jpg', 'photo', NULL, NULL,
                 '2024-01-02T23:59:00-00:00');",
    );

    let items = vault.read(&TimelineQuery::default()).items;
    assert_eq!(
        items
            .iter()
            .map(|item| item.title.as_str())
            .collect::<Vec<_>>(),
        [
            "unknown-zone.jpg",
            "creation-only.jpg",
            "takeout.jpg",
            "confirmed.jpg"
        ]
    );

    let unknown = items
        .iter()
        .find(|item| item.title == "unknown-zone.jpg")
        .and_then(|item| item.timestamp.as_ref())
        .expect("unknown-zone EXIF date");
    assert_eq!(unknown.value, "2024-01-02T23:59:00-00:00");
    assert_eq!((unknown.field, unknown.source), ("exif_date", "exif"));
    assert!(
        !unknown.has_time,
        "-00:00 does not confirm an absolute time"
    );

    let takeout = items
        .iter()
        .find(|item| item.title == "takeout.jpg")
        .and_then(|item| item.timestamp.as_ref())
        .expect("Takeout capture time");
    assert_eq!(takeout.field, "google_metadata_date");
    assert!(takeout.has_time);

    let creation_only = items
        .iter()
        .find(|item| item.title == "creation-only.jpg")
        .and_then(|item| item.timestamp.as_ref())
        .expect("creation date evidence");
    assert_eq!(
        (creation_only.field, creation_only.source),
        ("creation_date", "photo_index")
    );
    assert_eq!(creation_only.value, "2024-01-02T23:59:00-00:00");
    assert!(!creation_only.has_time);
}

#[test]
fn person_filter_matches_unicode_case_folded_names() {
    let vault = Vault::new("unicode-casefold");
    let archived_name = "Gro\u{00df}";
    vault.sql(&format!(
        "INSERT INTO gmail_messages (gmail_id, subject, sender)
         VALUES ('unicode-mail', 'Unicode mail', '{archived_name} <gross@example.invalid>');"
    ));

    let query = TimelineQuery {
        person: "GROSS".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(query), ["Unicode mail"]);
}

#[test]
fn person_filter_preserves_quoted_local_part_syntax() {
    let vault = mixed_vault("quoted-local-part");

    for address in [
        "\"first  last\"@example.invalid",
        "\"bare local\"@example.invalid",
    ] {
        let query = TimelineQuery {
            person: address.to_owned(),
            ..TimelineQuery::default()
        };
        assert_eq!(vault.titles(query), ["Quoted local note"], "{address}");
    }

    let collapsed_local_part = TimelineQuery {
        person: "\"first last\"@example.invalid".to_owned(),
        ..TimelineQuery::default()
    };
    assert!(vault.titles(collapsed_local_part).is_empty());
}

#[test]
fn person_filter_matches_original_and_collapsed_display_name_whitespace() {
    let vault = Vault::new("display-name-whitespace");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, sender)
         VALUES ('display-name', 'Collapsed display name',
                 '\"Alice  Smith\" <alice@example.invalid>'),
                ('display-name-tab', 'Tab display name',
                 '\"Bob\t Smith\" <bob@example.invalid>');",
    );

    let repeated_spaces = TimelineQuery {
        person: "Alice Smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(repeated_spaces), ["Collapsed display name"]);
    let original_spaces = TimelineQuery {
        person: "Alice  Smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(original_spaces), ["Collapsed display name"]);
    let lowercase_original_spaces = TimelineQuery {
        person: "alice  smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(
        vault.titles(lowercase_original_spaces),
        ["Collapsed display name"]
    );

    let tab = TimelineQuery {
        person: "Bob Smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(tab), ["Tab display name"]);
    let original_tab = TimelineQuery {
        person: "Bob\t Smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(original_tab), ["Tab display name"]);
}

#[test]
fn person_filter_normalizes_query_whitespace_for_display_names() {
    let vault = Vault::new("query-display-name-whitespace");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, sender)
         VALUES ('single-space-name', 'Single-space display name',
                 'Alice Smith <alice@example.invalid>');",
    );

    let repeated_spaces = TimelineQuery {
        person: "Alice  Smith".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(repeated_spaces), ["Single-space display name"]);
}

#[test]
fn person_filter_discards_comments_and_syntactic_whitespace() {
    let vault = Vault::new("commented-address");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, sender)
         VALUES ('commented-email', 'Commented address note',
                 'Alice <alice (nota) @example.invalid>');",
    );

    let query = TimelineQuery {
        person: "alice@example.invalid".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(query), ["Commented address note"]);
}

#[test]
fn first_group_recipient_name_matches_the_person_filter() {
    let vault = Vault::new("group-first-recipient");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, recipients)
         VALUES ('group-message', 'Group mail',
                 'Friends: Alice <alice@example.invalid>, Bob <bob@example.invalid>;');",
    );

    let first_recipient = TimelineQuery {
        person: "Alice".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(first_recipient), ["Group mail"]);

    let second_recipient = TimelineQuery {
        person: "Bob".to_owned(),
        ..TimelineQuery::default()
    };
    assert_eq!(vault.titles(second_recipient), ["Group mail"]);
}

#[test]
fn only_group_delimiters_split_names_not_quoted_comments_or_address_literals() {
    let vault = Vault::new("colon-boundaries");
    vault.sql(
        "INSERT INTO gmail_messages (gmail_id, subject, sender)
         VALUES ('quoted-name', 'Quoted name', '\"Alice: Smith\" <alice@example.invalid>'),
                ('commented-name', 'Commented name',
                 'Bob (region: West) <bob@example.invalid>'),
                ('ipv6-address', 'IPv6 address', 'carol@[IPv6:2001:db8::1]');",
    );

    for (person, title) in [
        ("Alice: Smith", "Quoted name"),
        ("Bob", "Commented name"),
        ("carol@[IPv6:2001:db8::1]", "IPv6 address"),
    ] {
        let query = TimelineQuery {
            person: person.to_owned(),
            ..TimelineQuery::default()
        };
        assert_eq!(vault.titles(query), [title], "{person}");
    }
}

#[test]
fn pages_hold_twenty_events_and_a_page_past_the_end_shows_the_last() {
    let vault = Vault::new("pages");
    vault.sql(
        "WITH RECURSIVE n(v) AS (SELECT 1 UNION ALL SELECT v + 1 FROM n WHERE v < 45)
         INSERT INTO photo_items (filename, media_type, google_metadata_date)
         SELECT printf('photo-%02d.jpg', v), 'photo',
                printf('2024-01-01T00:%02d:00Z', v) FROM n;",
    );
    let page = |page| {
        vault.read(&TimelineQuery {
            page,
            ..TimelineQuery::default()
        })
    };

    let second = page(2);
    assert_eq!((second.total, second.page, second.items.len()), (45, 2, 20));
    assert_eq!(second.items[0].title, "photo-21.jpg");
    let past = page(9);
    assert_eq!((past.page, past.items.len()), (3, 5));
}

#[test]
fn an_index_without_a_location_column_is_still_readable() {
    let vault = Vault::with_photo_columns("no-location", "");
    vault.sql("INSERT INTO photo_items (filename) VALUES ('old.jpg')");
    let data = vault.read(&TimelineQuery::default());

    assert!(!data.location_available);
    assert_eq!(data.items[0].media_type, "photo");
    assert_eq!(data.sources, ["photos"]);
}

#[test]
fn location_is_offered_only_when_some_record_has_one() {
    let vault = Vault::new("blank-location");
    vault.sql(
        "INSERT INTO photo_items (filename, location) VALUES ('a.jpg', NULL), ('b.jpg', '  ')",
    );

    assert!(!vault.read(&TimelineQuery::default()).location_available);
}

#[test]
fn a_missing_index_is_reported_instead_of_an_empty_timeline() {
    let root = std::env::temp_dir().join("lvault-timeline-absent");

    assert_eq!(
        read_timeline(&root, &TimelineQuery::default()),
        Err(DashboardError::RootUnavailable)
    );
}

#[test]
fn unusable_date_filters_are_explained() {
    let query = |from: &str, to: &str| TimelineQuery {
        date_from: from.to_owned(),
        date_to: to.to_owned(),
        ..TimelineQuery::default()
    };

    assert_eq!(query("2024-02-29", "").problem(), None);
    assert!(query("01/02/2024", "").problem().is_some());
    assert!(query("", "2023-02-29").problem().is_some());
    assert!(query("2024-02-02", "2024-02-01").problem().is_some());
}

#[test]
fn vault_fixture_closes_its_database_before_removing_the_temporary_directory() {
    let vault = Vault::new("cleanup");
    let root = vault.root.clone();

    drop(vault);

    assert!(
        !root.exists(),
        "temporary vault directory should be removed"
    );
}
