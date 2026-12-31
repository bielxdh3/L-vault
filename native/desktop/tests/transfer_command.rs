use lvault_desktop::transfer::{Kind, Order, parse};

fn restore(destination: &str) -> Order {
    Order {
        destination: destination.to_owned(),
        ..Order::new(Kind::Restore)
    }
}

fn absolute() -> String {
    std::env::temp_dir().join("out").display().to_string()
}

#[test]
fn a_restore_needs_a_full_destination_and_sane_numbers() {
    assert!(restore("").problem().is_some());
    assert!(restore("saida").problem().is_some());
    assert!(restore(&absolute()).problem().is_none());
    for (limit, run) in [("0", ""), ("1001", ""), ("x", ""), ("", "0"), ("", "-1")] {
        let order = Order {
            limit: limit.to_owned(),
            backup_run: run.to_owned(),
            ..restore(&absolute())
        };
        assert!(order.problem().is_some(), "{limit:?} {run:?}");
    }
    // The configured destination serves a replica with an empty field.
    assert!(Order::new(Kind::Replica).problem().is_none());
}

#[test]
fn the_command_gets_only_what_was_filled_in() {
    let order = restore(&absolute());
    assert_eq!(order.command(false), "restore-plan");
    assert_eq!(order.command(true), "restore");
    let expected = absolute();
    assert_eq!(
        order.options(),
        [
            "--destination",
            expected.as_str(),
            "--media-type",
            "all",
            "--conflict",
            "skip"
        ]
        .map(std::ffi::OsString::from)
    );
    assert!(Order::new(Kind::Replica).options().is_empty());
}

#[test]
fn the_answer_is_read_past_warnings_and_only_a_usable_plan_can_run() {
    let text = concat!(
        "Warning: something\n",
        r#"{"status":"planned","counts":{"selected":2,"errors":1},"items":[{"action":"reject","status":"error","error":"fora do cofre"},{"action":"overwrite","status":"planned"}]}"#,
        "\n",
    );
    let report = parse(Kind::Restore, false, text).expect("plan");
    assert!(report.executable);
    assert!(report.counts.contains(&("Sobrescritos", 1)));
    assert_eq!(report.errors, ["fora do cofre"]);

    for (kind, text) in [
        (Kind::Restore, r#"{"status":"rejected","errors":["não"]}"#),
        (
            Kind::Restore,
            r#"{"status":"planned","counts":{"selected":1,"errors":1}}"#,
        ),
        (
            Kind::Replica,
            r#"{"status":"incomplete","counts":{"selected":1},"errors":["manifesto"]}"#,
        ),
    ] {
        assert!(
            !parse(kind, false, text).expect("answer").executable,
            "{text}"
        );
    }
    assert!(parse(Kind::Restore, false, "Traceback: boom").is_none());
}

#[test]
fn an_error_of_a_copy_is_listed_once() {
    // A restore repeats each item's error; a replica also shortens the item's copy of it.
    for (kind, text, expected) in [
        (
            Kind::Restore,
            r#"{"status":"partial","errors":["negado","negado"],"items":[{"status":"error","error":"negado"},{"status":"error","error":"negado"}]}"#,
            vec!["negado", "negado"],
        ),
        (
            Kind::Replica,
            r#"{"status":"incomplete","errors":["caminho muito longo"],"items":[{"status":"error","error":"caminho muito"},{"status":"source_missing","error":"sumiu"}]}"#,
            vec!["caminho muito longo", "sumiu"],
        ),
    ] {
        assert_eq!(parse(kind, true, text).expect("result").errors, expected);
    }
}

#[test]
fn an_incomplete_plan_without_errors_says_what_was_left_behind() {
    let text = r#"{"status":"incomplete","counts":{"selected":1},"errors":[]}"#;
    let report = parse(Kind::Replica, false, text).expect("plan");
    assert!(report.executable);
    assert!(
        report
            .status_text()
            .is_some_and(|status| status.contains(".localvault_replica_staging_"))
    );
}
