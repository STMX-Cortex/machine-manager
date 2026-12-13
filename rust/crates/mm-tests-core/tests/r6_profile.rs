// SPDX-License-Identifier: Apache-2.0
//! `mm check` cases for own_files, including non-JSON TOML values.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
#[path = "../../mm-tests-jobs/tests/support/r6_cli.rs"]
mod cli;
use mm_tests_parity::*;

const REL: &str = "; fix: use a name relative to the data folder, inside it";
const TYPE: &str = "; fix: correct its type (README.md, Profile)";

fn check(td: &TempData, fields: &str) -> (i32, Vec<String>) {
    td.queue_dir(5);
    td.profile_with(&format!(
        "\n[[deletes.rules]]\nid = \"S1\"\ntype = \"own_files\"\n{fields}\n"
    ));
    let (rc, out) = cli::run(
        env!("CARGO_BIN_EXE_mm-r6-core-fixture"),
        &td.data,
        &["check"],
    );
    let lines = out
        .lines()
        .filter_map(|l| l.strip_prefix("E_PROFILE deletes rule S1: "))
        .map(String::from)
        .collect();
    (rc, lines)
}

#[test]
fn valid_relative_names_and_embedded_dots_are_accepted() {
    let td = temp_data("r6-check");
    let (rc, lines) = check(
        &td,
        r#"files = ["metrics.csv.1","alerts.jsonl.1","deletes.log.1","state/decisions.log.1","dots..here"]"#,
    );
    assert!(lines.is_empty(), "{lines:?}");
    assert_eq!(rc, 0);
}

#[test]
fn check_reports_each_bad_name_in_input_order() {
    let td = temp_data("r6-check");
    let (rc, lines) = check(
        &td,
        r#"slot_dir = "/abs"
files = ["/abs/x","../y","",7,"state/../old","state/./old","a//b","a/","a\u0000b","good"]"#,
    );
    let expected = [
        r#"slot_dir "/abs" is an absolute name"#,
        r#"files "/abs/x" is an absolute name"#,
        r#"files "../y" has a .. part"#,
        r#"files "" is an empty name"#,
        "files 7 is not a text name",
        r#"files "state/../old" has a .. part"#,
        r#"files "state/./old" has a . or empty part"#,
        r#"files "a//b" has a . or empty part"#,
        r#"files "a/" has a . or empty part"#,
        r#"files "a\u0000b" has a NUL character"#,
    ];
    assert_eq!(lines, expected.map(|line| format!("{line}{REL}")));
    assert_eq!(rc, 1);
}

#[test]
fn check_reports_wrong_rule_field_types_in_key_order() {
    let td = temp_data("r6-check");
    let (rc, lines) = check(&td, "slot_dir = 7\nslot_pattern = []\nfiles = \"abc\"");
    assert_eq!(
        lines,
        [
            "files is not a list of names",
            "slot_dir is not a name",
            "slot_pattern is not a text pattern"
        ]
        .map(|line| format!("{line}{TYPE}"))
    );
    assert_eq!(rc, 1);
}

#[test]
fn check_reports_dates_and_times_instead_of_aborting() {
    let td = temp_data("r6-check");
    let (rc, lines) = check(
        &td,
        r#"files = [1979-05-27,07:32:00,1979-05-27T07:32:00Z,1979-05-27T07:32:00,[1979-05-27],"good"]"#,
    );
    let values = [
        r#""datetime.date(1979, 5, 27)""#,
        r#""datetime.time(7, 32)""#,
        r#""datetime.datetime(1979, 5, 27, 7, 32, tzinfo=datetime.timezone.utc)""#,
        r#""datetime.datetime(1979, 5, 27, 7, 32)""#,
        r#"["datetime.date(1979, 5, 27)"]"#,
    ];
    assert_eq!(
        lines,
        values.map(|v| format!("files {v} is not a text name{REL}"))
    );
    assert_eq!(rc, 1);
    let (rc, lines) = check(&td, "slot_dir = 1979-05-27\nslot_pattern = 07:32:00");
    assert_eq!(
        lines,
        [
            "slot_dir is not a name",
            "slot_pattern is not a text pattern"
        ]
        .map(|l| format!("{l}{TYPE}"))
    );
    assert_eq!(rc, 1);
}

fn check_literal_rule_key(value: &str) {
    let td = temp_data("r6-literal-key");
    td.queue_dir(5);
    let profile = td.profile_with("\n[[deletes.rules]]\nid = \"S1\"\ntype = \"own_files\"\nslot_dir = \"evidence\"\nfiles = [\"old.log\"]\n");
    let base = read(&profile);
    write(&profile, format!("unrelated_date = {value}\n{base}"));
    let neutral = td.profile();
    write(&profile, format!("\"deletes.rules[0]\" = {value}\n{base}"));
    let loaded = td.profile();
    assert_eq!(
        loaded.get("deletes.rules[0]").unwrap(),
        neutral.get("unrelated_date").unwrap()
    );
    assert_eq!(loaded["deletes"]["rules"], neutral["deletes"]["rules"]);
    let (rc, out) = cli::run(
        env!("CARGO_BIN_EXE_mm-r6-core-fixture"),
        &td.data,
        &["check"],
    );
    assert_eq!(rc, 1, "{out}");
    let problems: Vec<_> = out
        .lines()
        .filter(|l| l.starts_with("E_PROFILE "))
        .collect();
    assert_eq!(problems.len(), 1, "{out}");
    assert!(
        problems[0].starts_with("E_PROFILE $: unknown key deletes.rules[0];"),
        "{out}"
    );
}

#[test]
fn recheck_literal_rule_key_is_a_separate_top_level_date() {
    check_literal_rule_key("2001-01-02");
}

#[test]
fn recheck_date_fields_below_a_literal_rule_key_do_not_change_the_real_rule() {
    check_literal_rule_key("{type='own_files',id='shadow',slot_dir=2001-01-02,files=[2001-01-03]}");
}
