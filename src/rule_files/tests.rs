// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use serde_json::json;

use super::*;

// A data dir of its own for a test
fn test_dir() -> PathBuf {
    glib::mkdtemp(std::env::temp_dir().join("dismas-test-XXXXXX")).unwrap()
}

fn rule(text: &str) -> SmartRule {
    SmartRule::new(&Query::parse(text, Mode::Rule)).unwrap()
}

// A rule whose text is `len` bytes long
fn rule_of_length(len: usize) -> Query {
    let by = Query::parse("a", Mode::Rule).to_text().len() - "a".len();
    let query = Query::parse(&"a".repeat(len - by), Mode::Rule);
    assert_eq!(query.to_text().len(), len);
    query
}

// A file as it would be edited by hand
fn write_file(dir: &Path, name: &str, contents: impl AsRef<[u8]>) {
    let path = path_in(dir, name).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn file_text_of(dir: &Path, name: &str) -> String {
    std::fs::read_to_string(path_in(dir, name).unwrap()).unwrap()
}

#[test]
fn a_rule_reads_back_as_it_was_saved() {
    let dir = test_dir();
    let saved = rule("Composer:bach  is:favorite-album sort:-added limit:20 by:album");
    // The canonical text, not the text as typed
    assert_eq!(
        saved.text(),
        "composer:bach is:favorite-album sort:-added limit:20 by:album"
    );
    save_in(&dir, "Bach", &saved).unwrap();
    assert_eq!(load_in(&dir, "Bach"), Ok(saved.clone()));
    assert_eq!(saved.query().unwrap().to_text(), saved.text());

    // On several lines, with the syntax first
    assert_eq!(
        file_text_of(&dir, "Bach"),
        "{\n  \"syntax\": 1,\n  \"rule\": \"composer:bach is:favorite-album sort:-added limit:20 by:album\"\n}\n"
    );

    // Quotes and backslashes, which JSON escapes
    let quoted = rule(r#"title:"Night and \"Day\"" path:a\b by:track"#);
    assert_eq!(
        quoted.text(),
        r#"title:"Night and \"Day\"" path:"a\\b" by:track"#
    );
    save_in(&dir, "Quoted", &quoted).unwrap();
    assert!(file_text_of(&dir, "Quoted").contains(r#"\"Night and \\\"Day\\\"\" path:\"a\\\\b\""#));
    assert_eq!(load_in(&dir, "Quoted"), Ok(quoted));

    // An empty rule is every track
    let all = rule("");
    assert_eq!(all.text(), "by:work");
    save_in(&dir, "All", &all).unwrap();
    assert_eq!(
        load_in(&dir, "All").unwrap().query().unwrap().to_text(),
        "by:work"
    );

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_keys_of_a_newer_version_are_kept() {
    let dir = test_dir();
    write_file(
        &dir,
        "Bach",
        r#"{"syntax": 1, "rule": "composer:bach by:album", "description": "For Sundays", "colors": [1, {"a": null}]}"#,
    );
    let loaded = load_in(&dir, "Bach").unwrap();
    assert_eq!(loaded.text(), "composer:bach by:album");
    assert_eq!(loaded.description(), Some("For Sundays"));

    let edited = loaded
        .with_query(&Query::parse("composer:handel", Mode::Rule))
        .unwrap();
    save_in(&dir, "Bach", &edited).unwrap();
    let text = file_text_of(&dir, "Bach");
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({
            "syntax": 1,
            "rule": "composer:handel by:work",
            "description": "For Sundays",
            "colors": [1, {"a": null}],
        })
    );
    // The keys Dismas writes come first
    assert!(
        text.starts_with("{\n  \"syntax\": 1,\n  \"rule\": "),
        "{text}"
    );

    // A new rule has none
    assert_eq!(
        SmartRule::new(&Query::parse("composer:handel", Mode::Rule)).unwrap(),
        SmartRule {
            text: "composer:handel by:work".to_string(),
            description: None,
            endless: false,
            others: Map::new(),
        }
    );

    std::fs::remove_dir_all(dir).unwrap();
}

// Keep Going is kept as `endless`, only when it's on, and a rule without a
// limit isn't endless, as it put all its tracks in the queue
#[test]
fn an_endless_rule_has_a_limit() {
    let dir = test_dir();
    let endless = rule("composer:bach limit:2h by:whole-work").with_endless(true);
    assert!(endless.is_endless());
    save_in(&dir, "Bach", &endless).unwrap();
    assert!(file_text_of(&dir, "Bach").contains("\"endless\": true"));
    assert_eq!(load_in(&dir, "Bach"), Ok(endless.clone()));
    let changed = endless
        .with_query(&Query::parse("composer:bach by:whole-work", Mode::Rule))
        .unwrap();
    assert!(!changed.is_endless());
    save_in(&dir, "Off", &endless.with_endless(false)).unwrap();
    assert!(!file_text_of(&dir, "Off").contains("endless"));
    // Not a boolean
    write_file(
        &dir,
        "Odd",
        r#"{"syntax": 1, "rule": "limit:1 by:work", "endless": "yes"}"#,
    );
    let odd = load_in(&dir, "Odd").unwrap();
    assert!(!odd.is_endless());
    save_in(&dir, "Odd", &odd).unwrap();
    assert!(!file_text_of(&dir, "Odd").contains("endless"));
    std::fs::remove_dir_all(dir).unwrap();
}

// A description is kept on one line, at most 200 characters, and an empty
// one is none; a file edited by hand can have anything
#[test]
fn a_description_is_kept_on_one_line() {
    let dir = test_dir();
    let described = rule("composer:bach by:album").with_description("  For\tlong\n Sundays ");
    assert_eq!(described.description(), Some("For long Sundays"));
    save_in(&dir, "Bach", &described).unwrap();
    assert_eq!(
        file_text_of(&dir, "Bach"),
        "{\n  \"syntax\": 1,\n  \"rule\": \"composer:bach by:album\",\n  \"description\": \"For long Sundays\"\n}\n"
    );
    assert_eq!(load_in(&dir, "Bach"), Ok(described.clone()));
    // Kept when the rule changes, and gone once it's emptied
    let changed = described
        .with_query(&Query::parse("composer:handel", Mode::Rule))
        .unwrap();
    assert_eq!(changed.description(), Some("For long Sundays"));
    assert_eq!(changed.with_description(" \n ").description(), None);
    assert!(!file_text_of(&dir, "Bach").is_empty());
    let long = "é".repeat(MAX_DESCRIPTION_LEN + 10);
    let cut = rule("").with_description(&long);
    assert_eq!(
        cut.description().unwrap().chars().count(),
        MAX_DESCRIPTION_LEN
    );

    // One that isn't text is left out, and isn't written twice
    write_file(
        &dir,
        "Odd",
        r#"{"syntax": 1, "rule": "by:work", "description": ["a"]}"#,
    );
    let odd = load_in(&dir, "Odd").unwrap();
    assert_eq!(odd.description(), None);
    save_in(&dir, "Odd", &odd.with_description("Mine")).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&file_text_of(&dir, "Odd")).unwrap(),
        json!({"syntax": 1, "rule": "by:work", "description": "Mine"})
    );

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_in_a_newer_syntax_is_left_alone() {
    let dir = test_dir();
    // Whatever the rest of it is, which a newer syntax can change
    let later = SYNTAX_VERSION + 1;
    for contents in [
        format!(r#"{{"syntax": {later}, "rule": "composer:bach plays@-26w:3.. by:album"}}"#),
        format!(r#"{{"syntax": {later}, "rule": {{"all": []}}}}"#),
        format!(r#"{{"syntax": {}}}"#, later + 1),
    ] {
        write_file(&dir, "Later", &contents);
        assert_eq!(load_in(&dir, "Later"), Err(LoadError::Newer), "{contents}");
        assert_eq!(file_text_of(&dir, "Later"), contents);
    }
    // It's listed, so that it can be deleted
    assert_eq!(
        playlists::sorted_names_in(&dir, Kind::SmartPlaylist).unwrap(),
        ["Later"]
    );

    std::fs::remove_dir_all(dir).unwrap();
}

// The syntax a file says, and its rule's text
fn syntax_and_text_of(dir: &Path, name: &str) -> (u64, String) {
    let keys = serde_json::from_str::<Value>(&file_text_of(dir, name)).unwrap();
    (
        keys["syntax"].as_u64().unwrap(),
        keys["rule"].as_str().unwrap().to_string(),
    )
}

// A rule that syntax 1 saved with `catalogue:`, the old name of
// `catalog:`, reads as it did, and stays in syntax 1 until its text is
// edited, which writes `catalog:` and syntax 2. 2026.12 leaves a file in
// syntax 2 alone, where it would read `catalog:` as a mistake
#[test]
fn a_rule_is_written_in_the_lowest_syntax_its_text_needs() {
    let dir = test_dir();
    write_file(
        &dir,
        "Brandenburg",
        r#"{"syntax": 1, "rule": "catalogue:bwv1046..1051 by:album"}"#,
    );
    let old = load_in(&dir, "Brandenburg").unwrap();
    assert_eq!(
        old.query().unwrap(),
        Query::parse("catalog:bwv1046..1051 by:album", Mode::Rule)
    );
    save_in(&dir, "Brandenburg", &old.with_description("Concertos")).unwrap();
    assert_eq!(
        syntax_and_text_of(&dir, "Brandenburg"),
        (1, "catalogue:bwv1046..1051 by:album".to_string())
    );

    // Typed with the old name, it's written with the new one
    let typed = rule("catalogue:bwv1047");
    save_in(&dir, "Second", &typed).unwrap();
    assert_eq!(
        syntax_and_text_of(&dir, "Second"),
        (2, "catalog:bwv1047 by:work".to_string())
    );
    assert_eq!(load_in(&dir, "Second"), Ok(typed));

    // A file edited by hand that says 1 for `catalog:` is put right
    write_file(&dir, "Hand", r#"{"syntax": 1, "rule": "catalog:op2"}"#);
    let hand = load_in(&dir, "Hand").unwrap();
    save_in(&dir, "Hand", &hand).unwrap();
    assert_eq!(
        syntax_and_text_of(&dir, "Hand"),
        (2, "catalog:op2".to_string())
    );

    // A rule without the new names stays readable by syntax 1
    save_in(&dir, "Bach", &rule("composer:bach title:catalog by:album")).unwrap();
    assert_eq!(syntax_and_text_of(&dir, "Bach").0, 1);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_that_is_not_a_rule_is_unreadable() {
    let dir = test_dir();

    // The limit on the size, which spaces after the JSON reach
    let padded = |len: usize| {
        let mut contents = br#"{"syntax": 1, "rule": "a"}"#.to_vec();
        contents.resize(len, b' ');
        contents
    };
    write_file(&dir, "Full", padded(MAX_FILE_SIZE));
    assert_eq!(load_in(&dir, "Full").unwrap().text(), "a");
    write_file(&dir, "Big", padded(MAX_FILE_SIZE + 1));
    assert_eq!(load_in(&dir, "Big"), Err(LoadError::Unreadable));

    for contents in [
        "",
        "composer:bach by:album",
        r#"["syntax", 1, "rule", "a"]"#,
        r#"{"syntax": 1, "rule": "a""#,
        r#"{"rule": "a"}"#,
        r#"{"syntax": 0, "rule": "a"}"#,
        r#"{"syntax": -1, "rule": "a"}"#,
        r#"{"syntax": 1.5, "rule": "a"}"#,
        r#"{"syntax": "1", "rule": "a"}"#,
        r#"{"syntax": 1}"#,
        r#"{"syntax": 1, "rule": null}"#,
        r#"{"syntax": 1, "rule": ["a"]}"#,
    ] {
        write_file(&dir, "Broken", contents);
        assert_eq!(
            load_in(&dir, "Broken"),
            Err(LoadError::Unreadable),
            "{contents}"
        );
    }
    // Not UTF-8
    write_file(&dir, "Latin", b"{\"syntax\": 1, \"rule\": \"\xe9t\xe9\"}");
    assert_eq!(load_in(&dir, "Latin"), Err(LoadError::Unreadable));
    // Nested deeper than the JSON reader goes
    let deep = format!(
        r#"{{"syntax": 1, "rule": "a", "x": {}{}}}"#,
        "[".repeat(1000),
        "]".repeat(1000)
    );
    write_file(&dir, "Deep", deep);
    assert_eq!(load_in(&dir, "Deep"), Err(LoadError::Unreadable));

    // Not a regular file: a folder, and a named pipe, which isn't waited on
    std::fs::create_dir(path_in(&dir, "Folder").unwrap()).unwrap();
    assert_eq!(load_in(&dir, "Folder"), Err(LoadError::Unreadable));
    utils::make_test_pipe(&path_in(&dir, "Pipe").unwrap());
    let pipe_dir = dir.clone();
    assert_eq!(
        utils::within_seconds(move || load_in(&pipe_dir, "Pipe")),
        Err(LoadError::Unreadable)
    );

    // Not there, and names that would reach other files, which no smart
    // playlist has
    assert_eq!(load_in(&dir, "Gone"), Err(LoadError::Missing));
    assert_eq!(load_in(&dir, "../Full"), Err(LoadError::Missing));
    assert_eq!(load_in(&dir, ""), Err(LoadError::Missing));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_rule_edited_by_hand_keeps_its_text() {
    let dir = test_dir();
    // With a problem, it's shown as it is, to be put right in the editor
    write_file(
        &dir,
        "Typo",
        r#"{"syntax": 1, "rule": "composr:bach  by:album"}"#,
    );
    let typo = load_in(&dir, "Typo").unwrap();
    assert_eq!(typo.text(), "composr:bach  by:album");
    assert_eq!(typo.query(), Err(RuleError::Problem));

    // Without one, it's carried out as it reads
    write_file(
        &dir,
        "Spaces",
        r#"{"syntax": 1, "rule": "  Composer:bach  "}"#,
    );
    let spaces = load_in(&dir, "Spaces").unwrap();
    assert_eq!(spaces.text(), "  Composer:bach  ");
    assert_eq!(spaces.query().unwrap().to_text(), "composer:bach by:work");

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn every_file_is_listed_with_what_is_wrong_with_it() {
    let dir = test_dir();
    assert_eq!(list_in(&dir), []);

    save_in(&dir, "Bach", &rule("composer:bach by:album")).unwrap();
    write_file(&dir, "Typo", r#"{"syntax": 1, "rule": "composr:bach"}"#);
    let long = format!(r#"{{"syntax": 1, "rule": "{}"}}"#, "a".repeat(MAX_RULE_LEN));
    write_file(&dir, "Long", long);
    let later = format!(r#"{{"syntax": {}, "rule": "a"}}"#, SYNTAX_VERSION + 1);
    write_file(&dir, "Later", later);
    write_file(&dir, "Broken", "composer:bach");
    // A saved playlist isn't one
    std::fs::write(dir.join("playlists").join("Mix.m3u8"), "").unwrap();

    let listed = list_in(&dir);
    let names: Vec<&str> = listed.iter().map(|listed| listed.name.as_str()).collect();
    assert_eq!(names, ["Bach", "Broken", "Later", "Long", "Typo"]);
    let rule_of = |name: &str| &listed.iter().find(|l| l.name == name).unwrap().rule;

    let bach = rule_of("Bach").as_ref().unwrap();
    assert_eq!(bach.text(), "composer:bach by:album");
    assert_eq!(bach.problem(), None);
    assert_eq!(rule_of("Broken"), &Err(LoadError::Unreadable));
    assert_eq!(rule_of("Later"), &Err(LoadError::Newer));
    let long = rule_of("Long").as_ref().unwrap();
    assert_eq!(long.problem().as_deref(), Some("The rule is too long"));
    // The rule's first error, as the searches show it
    let typo = rule_of("Typo").as_ref().unwrap();
    let error = Query::parse("composr:bach", Mode::Rule).problems()[0].message();
    assert!(error.contains("composr"), "{error}");
    assert_eq!(typo.problem(), Some(error));

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_stamps_change_with_the_files() {
    let dir = test_dir();
    let none = stamps_in(&dir);
    assert_eq!(none, Some(Stamps(Vec::new())));

    save_in(&dir, "Bach", &rule("composer:bach")).unwrap();
    let saved = stamps_in(&dir);
    assert_ne!(saved, none);
    assert_eq!(stamps_in(&dir), saved);
    // Saved again as it was, it's another file, which counts
    save_in(&dir, "Bach", &rule("composer:bach")).unwrap();
    let again = stamps_in(&dir);
    assert!(again.is_some());
    assert_ne!(again, saved);
    // Edited by hand in place, it keeps its inode, and its size or its
    // time tells
    write_file(&dir, "Bach", r#"{"syntax": 1, "rule": "composer:brahms"}"#);
    let edited = stamps_in(&dir);
    assert_ne!(edited, again);
    // A saved playlist isn't one
    std::fs::write(dir.join("playlists").join("Mix.m3u8"), "").unwrap();
    assert_eq!(stamps_in(&dir), edited);

    rename_in(&dir, "Bach", "Brahms").unwrap();
    assert_ne!(stamps_in(&dir), edited);
    std::fs::remove_file(path_in(&dir, "Brahms").unwrap()).unwrap();
    assert_eq!(stamps_in(&dir), none);

    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_query_with_an_error_is_not_a_rule() {
    let new = |text: &str, mode: Mode| SmartRule::new(&Query::parse(text, mode));
    assert_eq!(new("year:abc", Mode::Rule), Err(RuleError::Problem));
    assert_eq!(new("composr:bach", Mode::Rule), Err(RuleError::Problem));
    // A search with an error would print without the term, and find more
    assert_eq!(
        new("year:abc composer:bach", Mode::Search),
        Err(RuleError::Problem)
    );
    // A search without one, which reads back as a rule with one
    assert_eq!(new("is:missing", Mode::Search), Err(RuleError::Problem));
    // A search that reads back as a rule
    assert_eq!(
        new("composer:bach", Mode::Search).unwrap().text(),
        "composer:bach by:work"
    );
    // An edit is checked too
    assert_eq!(
        rule("a").with_query(&Query::parse("year:abc", Mode::Rule)),
        Err(RuleError::Problem)
    );
}

#[test]
fn the_editor_is_told_what_keeps_a_rule_from_being_saved() {
    let problem = |text: &str| problem_of(&Query::parse(text, Mode::Rule));
    // An empty rule picks every track, and can be saved
    assert_eq!(problem(""), None);
    assert_eq!(
        SmartRule::new(&Query::parse("", Mode::Rule))
            .unwrap()
            .text(),
        "by:work"
    );
    assert_eq!(problem("composer:bach sort:-added limit:20"), None);
    // The first error, as the row of a rule edited by hand shows it
    let message = problem("composr:bach year:abc").unwrap();
    assert!(message.contains("composr"), "{message}");
    let edited = SmartRule {
        text: "composr:bach year:abc".to_string(),
        description: None,
        endless: false,
        others: Map::new(),
    };
    assert_eq!(Some(message), edited.problem());
    let too_long = SmartRule {
        text: rule_of_length(MAX_RULE_LEN + 1).to_text(),
        description: None,
        endless: false,
        others: Map::new(),
    };
    assert!(problem(&too_long.text).is_some());
    assert_eq!(problem(&too_long.text), too_long.problem());
}

#[test]
fn a_rule_is_at_most_4_kib() {
    let longest = rule_of_length(MAX_RULE_LEN);
    let too_long = rule_of_length(MAX_RULE_LEN + 1);
    assert!(SmartRule::new(&longest).is_ok());
    assert_eq!(SmartRule::new(&too_long), Err(RuleError::TooLong));
    assert_eq!(rule("a").with_query(&too_long), Err(RuleError::TooLong));

    // Edited by hand, a longer one is shown, but not carried out
    let dir = test_dir();
    let text = too_long.to_text();
    write_file(&dir, "Long", json!({"syntax": 1, "rule": text}).to_string());
    let loaded = load_in(&dir, "Long").unwrap();
    assert_eq!(loaded.text(), text);
    assert_eq!(loaded.query(), Err(RuleError::TooLong));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_too_big_to_read_back_is_not_written() {
    let dir = test_dir();
    let notes = "x".repeat(MAX_FILE_SIZE - 100);
    write_file(
        &dir,
        "Notes",
        json!({"syntax": 1, "rule": "a", "notes": notes}).to_string(),
    );
    let loaded = load_in(&dir, "Notes").unwrap();
    let longer = loaded.with_query(&rule_of_length(MAX_RULE_LEN)).unwrap();
    assert!(save_in(&dir, "Notes", &longer).is_err());
    assert_eq!(load_in(&dir, "Notes"), Ok(loaded));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_new_smart_playlist_never_takes_the_place_of_another() {
    let dir = test_dir();
    let saved = rule("composer:bach");
    create_in(&dir, "Bach", &saved).unwrap();
    assert_eq!(load_in(&dir, "Bach"), Ok(saved.clone()));

    // Not over a smart playlist that took the name after it was checked
    let taken = create_in(&dir, "Bach", &rule("composer:brahms")).unwrap_err();
    assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(load_in(&dir, "Bach"), Ok(saved));
    // Which saving it again does, as the file is its own
    let edited = rule("composer:bach by:album");
    save_in(&dir, "Bach", &edited).unwrap();
    assert_eq!(load_in(&dir, "Bach"), Ok(edited));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn renaming_moves_the_file() {
    let dir = test_dir();
    let saved = rule("composer:bach");
    save_in(&dir, "Bach", &saved).unwrap();
    rename_in(&dir, "Bach", "Cantatas").unwrap();
    assert_eq!(load_in(&dir, "Cantatas"), Ok(saved.clone()));
    assert_eq!(load_in(&dir, "Bach"), Err(LoadError::Missing));

    for bad in ["", "../x", "a/b", ".hidden"] {
        assert!(rename_in(&dir, "Cantatas", bad).is_err(), "{bad:?}");
    }
    // Nor over a smart playlist that took the name after it was checked
    let other = rule("composer:brahms");
    save_in(&dir, "Brahms", &other).unwrap();
    let taken = rename_in(&dir, "Cantatas", "Brahms").unwrap_err();
    assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(load_in(&dir, "Brahms"), Ok(other));
    assert_eq!(load_in(&dir, "Cantatas"), Ok(saved));
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn names_that_would_reach_other_files_have_none() {
    let data = Path::new("/data");
    assert_eq!(
        path_in(data, "Bach"),
        Some(PathBuf::from("/data/playlists/Bach.rule"))
    );
    // A smart playlist has no queue
    for bad in ["", "../x", "/home/me/x", "a/b", "..", ".rule"] {
        assert_eq!(path_in(data, bad), None, "{bad:?}");
    }

    let dir = test_dir();
    for bad in ["", "../x"] {
        assert!(save_in(&dir, bad, &rule("a")).is_err(), "{bad:?}");
        assert!(trash_in(&dir, bad).is_err(), "{bad:?}");
    }
    // Nothing was written, not even the folder
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    std::fs::remove_dir_all(dir).unwrap();
}
