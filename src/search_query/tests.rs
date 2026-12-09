// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{values::period, *};

fn search(text: &str) -> Query {
    Query::parse(text, Mode::Search)
}

fn rule(text: &str) -> Query {
    Query::parse(text, Mode::Rule)
}

fn word(text: &str) -> Node {
    Node::Word(text.to_string())
}

fn kinds(query: &Query) -> Vec<ProblemKind> {
    query.problems().iter().map(|p| p.kind.clone()).collect()
}

// A track with the text of its tags and its fields, as `code\tvalue` lines
fn track<'a>(search_key: &'a str, fields: &'a str) -> Candidate<'a> {
    Candidate {
        search_key,
        fields,
        ..Default::default()
    }
}

const NOW: Context = Context { now: 1_793_448_000 };

fn finds(query: &str, candidate: &Candidate) -> bool {
    let parsed = search(query);
    let found = parsed.matches(candidate, &NOW);
    // With its relative dates worked out at that time, it finds the same,
    // whenever it's matched
    let resolved = parsed.at(&NOW);
    assert_eq!(
        resolved.matches(candidate, &Context { now: 0 }),
        found,
        "{query}"
    );
    found
}

const BACH: &str = "co\tjohann sebastian bach\nco\tbach, johann sebastian\nyr\t1985\n\
                    pf\treinhard goebel (violin)\nfm\tcantata\nky\tb minor\ncp\t1726/1731\nca\tbwv 1047\nln\t301\n\
                    re\t1986-11\nis\tlive\nge\tbaroque\n";

#[test]
fn and_binds_tighter_than_or() {
    assert_eq!(
        search("a OR b c").root,
        Node::Or(vec![word("a"), Node::And(vec![word("b"), word("c")])])
    );
    assert_eq!(
        search("(a OR b) c").root,
        Node::And(vec![Node::Or(vec![word("a"), word("b")]), word("c")])
    );
    assert_eq!(
        search("a AND b").root,
        Node::And(vec![word("a"), word("b")])
    );
    assert_eq!(
        search("NOT a -b").root,
        Node::And(vec![
            Node::Not(Box::new(word("a"))),
            Node::Not(Box::new(word("b")))
        ])
    );
    // Two "-" cancel out
    assert_eq!(search("--a").root, word("a"));
}

#[test]
fn what_doesnt_parse_is_ignored_in_a_search() {
    for text in ["a )", "a -", "a OR", "OR a", "a AND", "AND a", "(a", "a ( "] {
        assert_eq!(search(text).root, word("a"), "{text}");
        assert!(!search(text).has_errors(), "{text}");
        assert!(rule(text).has_errors(), "{text}");
    }
    assert!(search("").matches_all());
    assert!(search("   ").matches_all());
    assert!(search("-").matches_all());
}

#[test]
fn quotes_make_phrases() {
    assert_eq!(search("\"Ach  Gott\"").root, word("ach gott"));
    assert_eq!(
        search("„Ach Gott“").root,
        Node::And(vec![word("\"ach"), word("gott\"")])
    );
    let query = search(r#"title:"ach \"gott\"""#);
    let Node::Term(term) = &query.root else {
        panic!()
    };
    assert_eq!(term.test, Test::Contains("ach \"gott\"".to_string()));
    // OR, AND and parentheses in quotes are text
    assert_eq!(search("\"a OR (b)\"").root, word("a or (b)"));
}

#[test]
fn a_quote_inside_a_word_is_searched_for() {
    let candidate = track(
        "blue monday 12\" version new order",
        "ti\tblue monday 12\" version\n",
    );
    assert_eq!(
        search("12\" version").root,
        Node::And(vec![word("12\""), word("version")])
    );
    assert!(finds("12\" version", &candidate));
    assert!(finds("title:12\"", &candidate));
    assert!(finds("\"12\\\" version\"", &candidate));
    assert!(finds("title:\"12\\\" version\"", &candidate));
    // A typographic quote is folded to it
    assert!(finds("12” version", &candidate));
    // And so is a double prime, in the search and in the tags
    assert!(finds("12″ version", &candidate));
    let key = crate::audio::normalize_search_text("Blue Monday 12″ Version");
    assert!(finds("12\" version", &track(&key, "")));
    // A phrase after it still is one
    assert!(finds("12\" \"blue monday\"", &candidate));
    assert!(!finds("12\" \"monday blue\"", &candidate));
    assert!(search("12\" version").problems().is_empty());
    // A rule wants it in a phrase, which is how a rule printed from the
    // search has it
    assert_eq!(kinds(&rule("12\" version")), [ProblemKind::QuoteInWord]);
    assert_eq!(kinds(&rule("title:12\"")), [ProblemKind::QuoteInWord]);
    assert_eq!(kinds(&rule("composer: 12\"")), [ProblemKind::QuoteInWord]);
    // An unclosed one is refused wherever it is
    assert_eq!(kinds(&rule("is:\"live")), [ProblemKind::Incomplete]);
    assert_eq!(kinds(&rule("sort:\"added")), [ProblemKind::Incomplete]);
    assert_eq!(kinds(&rule("composer: \"bach")), [ProblemKind::Incomplete]);
    assert_eq!(
        search("12\" version").to_text(),
        "\"12\\\"\" version by:work"
    );
}

#[test]
fn unknown_names_before_a_colon_are_text() {
    assert_eq!(
        search("Re: x").root,
        Node::And(vec![word("re:"), word("x")])
    );
    assert!(search("Re: x").problems().is_empty());
    assert_eq!(search("12:30").root, word("12:30"));
    // A pasted "This Is: Bach" isn't the flag
    assert_eq!(
        search("This Is: Bach").root,
        Node::And(vec![word("this"), word("is:"), word("bach")])
    );
    // A name close to a field's gets a hint
    let query = search("composr:bach");
    assert_eq!(query.root, word("composr:bach"));
    assert_eq!(
        kinds(&query),
        [ProblemKind::DidYouMean {
            typed: "composr".to_string(),
            field: "composer"
        }]
    );
    assert!(!query.has_errors());
    assert!(rule("composr:bach").has_errors());
}

#[test]
fn hints_dont_stop_a_search() {
    let query = search("!");
    assert_eq!(kinds(&query), [ProblemKind::LoneBang]);
    assert!(!query.has_errors());
    let query = search(">2000");
    assert_eq!(query.root, word(">2000"));
    assert_eq!(kinds(&query), [ProblemKind::NoFieldToCompare]);
    let query = search("sort:-plays bach limit:10");
    assert_eq!(query.root, word("bach"));
    assert_eq!(kinds(&query), [ProblemKind::DirectiveInSearch]);
    assert!(!query.has_errors());
    assert_eq!(*query.directives(), Directives::default());
}

#[test]
fn spaces_after_a_fields_colon_are_skipped() {
    let candidate = track("", BACH);
    assert!(finds("Composer: Bach", &candidate));
    assert!(finds("composer:  bach", &candidate));
    // But not into another field's term
    assert_eq!(search("composer: year:1985").root, search("year:1985").root);
    // While it's typed, a field without a value matches everything
    assert!(search("bach composer:").problems().is_empty());
    assert_eq!(search("bach composer:").root, word("bach"));
    assert!(rule("bach composer:").has_errors());
}

#[test]
fn text_fields_contain_or_equal() {
    let candidate = track("", BACH);
    assert!(finds("composer:bach", &candidate));
    assert!(finds("composer:=\"johann sebastian bach\"", &candidate));
    assert!(finds("composer:==\"Bach, Johann Sebastian\"", &candidate));
    assert!(!finds("composer:=bach", &candidate));
    assert!(finds("people:goebel", &candidate));
    assert!(finds("performer:=\"reinhard goebel\"", &candidate));
    assert!(finds("performer:\"goebel (violin)\"", &candidate));
    assert!(!finds("performer:=reinhard", &candidate));
    assert!(finds("form:cantata genre:baroque", &candidate));
    assert!(finds("key:\"b minor\"", &candidate));
    // A span, which a date finds inside it
    assert!(finds("composed:1728", &candidate));
    assert!(finds("composed:1730..1740", &candidate));
    assert!(!finds("composed:<1726", &candidate));
    assert!(!finds("key:\"b-flat minor\"", &candidate));
    let query = search("title:<b");
    assert_eq!(kinds(&query), [ProblemKind::CantCompare(Field::Title)]);
    assert!(query.has_errors());
}

// A date finds what the Works page shows of the span, see
// `DateSpan::parse()`: "1791/1800" for one written the wrong way round,
// and "1791" for one with an end that can't be read
#[test]
fn spans_find_the_dates_shown() {
    let reversed = track("", "cp\t1800/1791\n");
    assert!(finds("composed:1795", &reversed));
    assert!(finds("composed:1791", &reversed));
    assert!(!finds("composed:1801", &reversed));
    let half = track("", "cp\t?/1791\n");
    assert!(finds("composed:1791", &half));
    assert!(!finds("composed:1792", &half));
}

#[test]
fn not_equal_is_minus_equal() {
    let without = track("", "yr\t1985\n");
    let candidate = track("", BACH);
    // On a track without the field, both are true
    assert!(finds("composer:!=bach", &without));
    assert!(finds("-composer:=bach", &without));
    // On a track with two values, both are true unless a value is equal
    assert!(finds("composer:!=telemann", &candidate));
    assert!(!finds("composer:<>\"johann sebastian bach\"", &candidate));
    assert_eq!(
        search("composer:!=bach").root,
        search("-composer:=bach").root
    );
}

#[test]
fn missing_values_are_false_and_true_under_minus() {
    let without = track("", "ti\tsong\n");
    assert!(!finds("year:1985", &without));
    assert!(finds("-year:1985", &without));
    assert!(!finds("year:<2000", &without));
    assert!(finds("-composer:bach", &without));
    assert!(finds("has:title", &without));
    assert!(!finds("has:composer", &without));
    assert!(finds("-has:composer", &without));
    assert!(finds("has:year", &track("", BACH)));
    assert!(search("has:nothing").has_errors());
    // To find tracks without a field, a rule writes -has:
    assert!(rule("composer:=\"\"").has_errors());
}

#[test]
fn numbers_compare_and_take_ranges() {
    let candidate = track("", "tn\t7\n");
    for (query, found) in [
        ("track:7", true),
        ("track:=7", true),
        ("track:<9", true),
        ("track:<7", false),
        ("track:<=7", true),
        ("track:>6", true),
        ("track:>=8", false),
        ("track:5..9", true),
        ("track:8..", false),
        ("track:..7", true),
    ] {
        assert_eq!(finds(query, &candidate), found, "{query}");
    }
    assert!(search("track:abc").has_errors());
    assert!(search("track:..").has_errors());
    assert!(search("track:>5..9").has_errors());
    // A reversed range reads as open while it's typed at the end
    assert!(finds("track:5..1", &candidate));
    assert_eq!(
        kinds(&search("track:9..5 bach")),
        [ProblemKind::ReversedRange]
    );
}

#[test]
fn years_compare_and_take_ranges_as_dates() {
    // BACH is from 1985, as a number of a year was before year: took dates
    let candidate = track("", BACH);
    for (query, found) in [
        ("year:1985", true),
        ("year:=1985", true),
        ("year:<1990", true),
        ("year:<1985", false),
        ("year:<=1985", true),
        ("year:>1984", true),
        ("year:>=1986", false),
        ("year:1980..1990", true),
        ("year:1986..", false),
        ("year:..1985", true),
    ] {
        assert_eq!(finds(query, &candidate), found, "{query}");
    }
    assert!(search("year:abc").has_errors());
    assert!(search("year:..").has_errors());
    assert!(search("year:>1980..1990").has_errors());
    // A reversed range, or one whose end is still being typed, reads as
    // open at the end of the search
    assert!(finds("year:1980..1", &candidate));
    assert!(finds("year:1980..19", &candidate));
    assert_eq!(
        kinds(&search("year:1990..1980 bach")),
        [ProblemKind::ReversedRange]
    );
}

#[test]
fn years_find_months_and_days() {
    let candidate = track("", "yr\t1965-03-12\n");
    for (query, found) in [
        ("year:1965", true),
        ("year:1965-03", true),
        ("year:1965-03-12", true),
        ("year:1965-04", false),
        ("year:1965-03-13", false),
        ("year:<1965-03-12", false),
        ("year:<=1965-03", true),
        ("year:1965-03-01..1965-03-31", true),
    ] {
        assert_eq!(finds(query, &candidate), found, "{query}");
    }
    // A recording made over months is found in each of them
    let sessions = track("", "yr\t1959-11-02/1960-02-20\n");
    assert!(finds("year:1959", &sessions));
    assert!(finds("year:1960", &sessions));
    assert!(!finds("year:1961", &sessions));
    // Dates written loosely in the tags are found by what they have
    for loose in ["yr\t2005-00-00\n", "yr\t2005-3\n", "yr\t2005-03-12t20:00\n"] {
        assert!(finds("year:2005", &track("", loose)), "{loose}");
    }
    assert!(finds("year:2005-03", &track("", "yr\t2005-3\n")));
}

// A date with a time, as iTunes and ID3v2.4 write them, is its day: the
// fields keep it folded, with a "t" before the time
#[test]
fn a_date_with_a_time_is_its_day() {
    let tag = "1986-11-04T10:00:00";
    // As `FieldParts::encode()` writes it
    let fields = format!("rd\t{}\n", crate::audio::normalize_search_text(tag));
    assert_eq!(fields, "rd\t1986-11-04t10:00:00\n");
    let candidate = track("", &fields);
    for (text, found) in [
        ("recorded:1986-11-04", true),
        ("recorded:1986-11", true),
        ("recorded:1986-11-20", false),
        ("recorded:<1986-11-04", false),
        ("recorded:>1986-11-04", false),
        ("-recorded:1986-11-20", true),
    ] {
        let query = rule(text);
        assert!(query.problems().is_empty(), "{text}");
        assert_eq!(query.matches(&candidate, &NOW), found, "{text}");
    }
}

#[test]
fn a_date_still_being_typed_is_left_out() {
    let candidate = track("", BACH);
    for text in [
        "year:19",
        "year:1985-",
        "year:1985-0",
        "year:1985-1",
        "year:1985-01-3",
        "released:-",
        "released:-3",
        "year:1985 bach year:2",
    ] {
        assert!(search(text).problems().is_empty(), "{text}");
    }
    // It doesn't narrow the search until it's whole
    assert!(finds("bach year:19", &track("bach", BACH)));
    assert!(finds("year:19", &candidate));
    // What can't become a date is a mistake at once
    for text in [
        "year:19651",
        "year:1965-13",
        "year:2005-00",
        "year:1965-02-3",
        "year:1965-1965",
        "year:1965-03-12-",
    ] {
        assert_eq!(
            kinds(&search(text)),
            [ProblemKind::NotADate(Field::Year)],
            "{text}"
        );
    }
    // Not before another word, nor in a rule, which is saved as it is
    assert!(search("year:19 bach").has_errors());
    assert_eq!(kinds(&rule("year:19")), [ProblemKind::Incomplete]);
}

#[test]
fn a_range_still_being_typed_is_open_in_a_search_only() {
    for (text, printed) in [
        ("track:5..1", "track:5.. by:work"),
        ("year:1980..19", "year:1980.. by:work"),
        ("released:1986..1985", "released:1986.. by:work"),
        ("length:3:00..4:", "length:3:00.. by:work"),
        ("catalog:bwv1046..10", "catalog:bwv1046.. by:work"),
    ] {
        // A search reads it as open, and a rule printed from the search
        // keeps it so, with the directives after it
        let query = search(text);
        assert!(query.problems().is_empty(), "{text}");
        assert_eq!(query.to_text(), printed, "{text}");
        assert_eq!(rule(printed).root, query.root, "{text}");
        // A rule is saved as it is
        assert_eq!(kinds(&rule(text)), [ProblemKind::Incomplete], "{text}");
    }
}

#[test]
fn lengths_are_compared_in_seconds() {
    let candidate = track("", BACH);
    assert!(finds("length:>5min", &candidate));
    assert!(finds("length:4:00..5:01", &candidate));
    assert!(!finds("length:<5:01", &candidate));
    assert!(finds("length:301", &candidate));
    // "m" isn't a unit, as it's months in dates
    assert_eq!(
        kinds(&search("length:5m bach")),
        [ProblemKind::NotALength(Field::Length)]
    );
}

#[test]
fn a_length_still_being_typed_is_left_out() {
    let candidate = track("", BACH);
    for text in [
        "length:3:",
        "length:1:02:",
        "length:5m",
        "length:5mi",
        "length:5min3",
        "length:>3:",
    ] {
        assert!(search(text).problems().is_empty(), "{text}");
        // It doesn't narrow the search until it's whole
        assert!(finds(text, &candidate), "{text}");
    }
    // A range's end still being typed reads as open
    assert!(finds("length:3:00..4:", &candidate));
    assert!(!finds("length:6:00..7:", &candidate));
    assert!(finds("length:..4:", &candidate));
    // What can't become a length is a mistake even while it's typed
    for text in ["length:5x", "length:3::", "length:abc"] {
        assert_eq!(
            kinds(&search(text)),
            [ProblemKind::NotALength(Field::Length)],
            "{text}"
        );
    }
    // Not before another word, nor in a rule, which is saved as it is
    assert!(search("length:3: bach").has_errors());
    assert_eq!(kinds(&rule("length:3:")), [ProblemKind::Incomplete]);
}

#[test]
fn dates_are_periods_and_relative_ones_moments() {
    let candidate = track("", BACH);
    for (query, found) in [
        ("released:1986", true),
        ("released:1986-11", true),
        ("released:1986-11-04", true),
        ("released:1986-12", false),
        ("released:<1987", true),
        ("released:<1986", false),
        ("released:>1985", true),
        ("released:>1986", false),
        ("released:1980..1986", true),
        ("released:1987..", false),
        // Since then; NOW is in 2026
        ("released:-50y", true),
        ("released:-30y", false),
        ("released:<-30y", true),
        ("released:..-30y", true),
    ] {
        assert_eq!(finds(query, &candidate), found, "{query}");
    }
    let span = track("", "rd\t1937-11-08/1938-03-08\n");
    assert!(finds("recorded:1938", &span));
    assert!(finds("recorded:1937-12", &span));
    assert!(!finds("recorded:1938-04", &span));
    assert!(search("released:yesterday").has_errors());
    assert!(search("released:-3x").has_errors());
    // A unit of more than one byte isn't cut in two
    assert!(search("played:-é").has_errors());
    assert!(search("released:-3日").has_errors());
}

#[test]
fn parses_of_relative_dates_are_equal() {
    // The time isn't worked out until the query is matched, so that the
    // album search can tell results for the search that's shown
    let first = search("released:-7d");
    std::thread::sleep(std::time::Duration::from_millis(1100));
    assert_eq!(first, search("released:-7d"));
    let Node::Term(term) = &first.root else {
        panic!()
    };
    assert_eq!(
        term.test,
        Test::Dates(DateRange {
            from: Some(values::DatePoint::Ago {
                count: 7,
                unit: values::DateUnit::Day
            }),
            until: None,
        })
    );
    // An absolute one is worked out in local time
    let Node::Term(term) = &search("released:2026").root else {
        panic!()
    };
    let (start, end) = period("2026").unwrap();
    assert_eq!(
        term.test,
        Test::Dates(DateRange {
            from: Some(values::DatePoint::At(start)),
            until: Some(values::DatePoint::At(end)),
        })
    );
}

#[test]
fn catalog_numbers_are_found_whatever_their_spacing() {
    let candidate = track("", BACH);
    assert!(finds("catalog:bwv1047", &candidate));
    assert!(finds("catalog:\"BWV 1047\"", &candidate));
    assert!(finds("catalog:bwv", &candidate));
    assert!(finds("catalog:bwv1046..1051", &candidate));
    assert!(!finds("catalog:bwv1048..", &candidate));
    assert!(!finds("catalog:k", &candidate));
    assert!(search("catalog:nothing").has_errors());
}

#[test]
fn flags_and_the_tracks_own_state() {
    let candidate = track("", BACH);
    assert!(finds("is:live", &candidate));
    assert!(!finds("is:partial", &candidate));
    assert!(finds("-is:partial", &candidate));
    let favorite = Candidate {
        favorite: true,
        missing: true,
        ..candidate
    };
    assert!(finds("is:favorite is:missing", &favorite));
    assert!(!finds("is:favorite", &candidate));
    assert_eq!(
        kinds(&search("is:loved")),
        [ProblemKind::UnknownFlag("loved".to_string())]
    );
}

#[test]
fn paths_are_the_shown_ones() {
    let path = std::path::Path::new("/music/Bach/Cantatas/BWV 1.flac");
    let candidate = Candidate {
        path: Some(path),
        ..Default::default()
    };
    assert!(finds("path:bach/cantatas", &candidate));
    assert!(finds("path:/music/bach", &candidate));
    assert!(!finds("path:ach/cantatas", &candidate));
    assert!(!finds("path:/bach", &candidate));
    // A word with a "/" is a plain word
    assert_eq!(search("bach/cantatas").root, word("bach/cantatas"));
}

#[test]
fn field_groups_apply_the_field_to_each_value() {
    let candidate = track("", BACH);
    assert_eq!(
        search("composer:(bach OR handel)").root,
        search("composer:bach OR composer:handel").root
    );
    assert_eq!(
        search("composer:(bach -handel)").root,
        search("composer:bach -composer:handel").root
    );
    assert!(finds(
        "composer:(handel OR bach) year:(<1960 OR >1980)",
        &candidate
    ));
    assert!(!finds("year:(<1960 OR >1990)", &candidate));
    assert_eq!(
        kinds(&search("composer:(title:x)")),
        [ProblemKind::FieldInGroup]
    );
    // A space before the parenthesis is skipped as before a value
    assert_eq!(
        search("composer: (bach OR handel)").root,
        search("composer:(bach OR handel)").root
    );
}

#[test]
fn errors_make_the_query_match_nothing() {
    let candidate = track("johann sebastian bach live", BACH);
    for text in [
        "year:abc",
        "bach year:abc",
        "bach OR year:abc",
        "-(year:abc OR live)",
        "-year:abc -live",
        "composer::bach",
    ] {
        let query = search(text);
        assert!(query.has_errors(), "{text}");
        assert!(query.has_errors(), "{text}");
        assert!(!query.matches_all(), "{text}");
        assert!(!query.matches(&candidate, &NOW), "{text}");
    }
    assert_eq!(kinds(&search("composer::x")), [ProblemKind::Reserved]);
}

#[test]
fn plain_words_search_the_text_of_the_tags() {
    let candidate = track("johann sebastian bach brandenburg concerto bwv1047", "");
    assert!(finds("bach", &candidate));
    assert!(finds("Bach BRANDENBURG", &candidate));
    assert!(finds("bwv1047", &candidate));
    assert!(!finds("handel", &candidate));
    assert!(finds("handel OR bach", &candidate));
    assert!(!finds("-bach", &candidate));
    assert!(finds("\"sebastian bach\"", &candidate));
}

// Pasted text: problems told once are told once among many others, and
// a long name before a colon is no near name
#[test]
fn a_pasted_text_tells_each_problem_once() {
    let n = 2_000;
    let lone = "! ".repeat(n);
    let count =
        |query: &Query, kind: ProblemKind| kinds(query).into_iter().filter(|k| *k == kind).count();
    let deep = search(&format!("{lone}{}", "(".repeat(MAX_DEPTH + n)));
    assert_eq!(count(&deep, ProblemKind::LoneBang), n);
    assert_eq!(count(&deep, ProblemKind::TooDeep), 1);
    let directives = search(&format!("{lone}{}", "sort:-plays ".repeat(n)));
    assert_eq!(count(&directives, ProblemKind::DirectiveInSearch), 1);
    // Each branch of a long OR of directives, in one pass
    let branches = rule(&vec!["by:album"; 50 * n].join(" OR "));
    assert_eq!(count(&branches, ProblemKind::NestedDirective), 50 * n);
    let name = "a".repeat(10 * n);
    let query = search(&format!("{name}:x"));
    assert_eq!(kinds(&query), []);
    assert_eq!(query.root, word(&format!("{name}:x")));
    // A near name still gets its hint at the most edits it allows
    for typed in ["compoer", "compooser", "yeqr", "yeaar"] {
        assert!(
            matches!(
                kinds(&search(&format!("{typed}:x")))[..],
                [ProblemKind::DidYouMean { .. }]
            ),
            "{typed}"
        );
    }
}

#[test]
fn deep_parentheses_are_capped() {
    let deep = format!("{}bach{}", "(".repeat(100), ")".repeat(100));
    let query = search(&deep);
    assert_eq!(kinds(&query), [ProblemKind::TooDeep]);
    assert!(!query.has_errors());
    assert!(rule(&deep).has_errors());
    // A long run of "-" doesn't go deep either
    let negated = format!("{}bach", "-".repeat(10_001));
    assert_eq!(search(&negated).root, Node::Not(Box::new(word("bach"))));
}

#[test]
fn rules_refuse_what_a_search_lets_through() {
    for text in [
        "composr:bach",
        "bach*",
        "title:a?",
        "@x",
        "[x]",
        "composer:",
        "\"unclosed",
        "title:\"unclosed",
        "composer: \"unclosed",
        "is:\"live",
        "sort:\"added",
        "12\"",
        "composer: 12\"",
        "(bach",
        "!",
        ">2000",
        "sort:nothing",
        "limit:0",
        "limit:many",
        "by:composer",
        "by:whole",
        "is:missing",
    ] {
        assert!(rule(text).has_errors(), "{text}");
    }
    // Quoted, the characters are fine
    assert!(!rule("\"bach*\"").has_errors());
    assert!(!rule("title:\"a?\"").has_errors());
}

#[test]
fn is_missing_is_only_for_the_queue() {
    // It finds tracks of the queue whose files are gone, which the library
    // never has
    assert!(!search("is:missing").has_errors());
    assert_eq!(kinds(&rule("is:missing")), [ProblemKind::MissingInRule]);
    assert_eq!(
        kinds(&rule("bach -is:missing")),
        [ProblemKind::MissingInRule]
    );
}

#[test]
fn rules_take_directives() {
    let query = rule("composer:bach sort:-released,album pick:-year limit:1h30min by:album");
    assert!(query.problems().is_empty(), "{:?}", query.problems());
    assert_eq!(query.root, search("composer:bach").root);
    let directives = query.directives();
    // The dates go by the albums' dates, as the Sort menu's sorts do, and
    // `year` is the Recorded sort, as `year:` goes on to its dates
    assert_eq!(
        directives.sort,
        [
            SortKey {
                by: SortBy::Date(DateKind::Released),
                descending: true
            },
            SortKey {
                by: SortBy::Album,
                descending: false
            }
        ]
    );
    assert_eq!(
        directives.pick,
        [SortKey {
            by: SortBy::Date(DateKind::Recorded),
            descending: true
        }]
    );
    assert_eq!(directives.limit, Some(Limit::Duration(5400)));
    assert_eq!(directives.by, Unit::Album);
    assert_eq!(
        rule("limit:100").directives().limit,
        Some(Limit::Count(100))
    );
    assert_eq!(
        rule("sort:-added,length").directives().sort,
        [
            SortKey {
                by: SortBy::Field(Field::Added),
                descending: true
            },
            SortKey {
                by: SortBy::Field(Field::Length),
                descending: false
            }
        ]
    );
    // Text fields other than the queue's sorts don't sort
    assert!(rule("sort:genre").has_errors());
}

// A search for an empty value is an error too, as a rule with one is: a
// search without an error prints a rule that can be saved
#[test]
fn a_search_for_an_empty_value_is_an_error() {
    for (text, field) in [
        ("composer:=\"\"", Field::Composer),
        ("composer:=\" \"", Field::Composer),
        ("composer:=\u{301}", Field::Composer),
        ("genre:!=\"\"", Field::Genre),
    ] {
        let searched = search(text);
        assert!(searched.has_errors(), "{text}");
        assert_eq!(
            kinds(&searched),
            [ProblemKind::EqualsEmpty(field)],
            "{text}"
        );
        assert_eq!(
            kinds(&rule(text)),
            [ProblemKind::EqualsEmpty(field)],
            "{text}"
        );
    }
}

// A rule, which is strict, doesn't take a typo near a field or a flag as
// plain words, which would find nothing. A search does, as pasted text
// has them
#[test]
fn a_rule_refuses_typos_that_a_search_takes_as_words() {
    for (text, kind) in [
        ("is: live", ProblemKind::Incomplete),
        ("has: composer", ProblemKind::Incomplete),
        ("composer :bach", ProblemKind::ReservedCharacter(':')),
        ("!composer:bach", ProblemKind::LoneBang),
        ("!plays@-26w:>=3", ProblemKind::LoneBang),
    ] {
        assert_eq!(kinds(&rule(text)), [kind], "{text}");
        assert!(!search(text).has_errors(), "{text}");
    }
    assert!(matches!(rule("composer: bach").root, Node::Term(_)));
    assert!(rule("composer: bach").problems().is_empty());
    assert!(rule("\":bach\"").problems().is_empty());
}

// A directive applies to the whole rule, so a rule refuses one under a "-"
// or NOT, or that's all of a branch of an OR, which the printed rule would
// drop. Each is told once. Among the terms of a branch it's fine, as the
// printed rule has it there
#[test]
fn a_rule_refuses_directives_under_a_minus_not_or_or() {
    for text in [
        "-sort:title",
        "NOT limit:5 bach",
        "-(bach pick:random)",
        "bach OR by:album",
        "by:album OR bach",
        "(bach OR per:album)",
        "-(bach OR by:album)",
    ] {
        assert_eq!(kinds(&rule(text)), [ProblemKind::NestedDirective], "{text}");
    }
    let query = rule("by:album OR sort:title OR bach");
    assert_eq!(
        query
            .problems()
            .iter()
            .map(|p| p.span.clone())
            .collect::<Vec<_>>(),
        [0..8, 12..22]
    );
    // Not one among the terms of a branch, in the middle of them
    let query = rule("by:album OR bach per:album OR sort:title");
    assert_eq!(
        query
            .problems()
            .iter()
            .map(|p| p.span.clone())
            .collect::<Vec<_>>(),
        [0..8, 30..40]
    );
    for text in [
        "bach OR handel by:album",
        "(bach OR handel) by:album",
        "(bach by:album)",
        "bach -live by:album",
    ] {
        assert!(rule(text).problems().is_empty(), "{text}");
    }
}

#[test]
fn a_rule_reads_what_its_directives_go_by_too() {
    let needs = |text: &str| rule(text).rule_needs();
    assert_eq!(needs("composer:bach"), rule("composer:bach").needs());
    assert!(!needs("composer:bach sort:album,-recorded").stats);
    assert!(needs("pick:-plays").stats);
    assert!(needs("sort:played").stats);
    // The shuffle goes by what was heard
    assert!(needs("pick:shuffle").stats);
    assert!(!needs("pick:random").stats);
    assert!(needs("sort:-favorited").favorites);
    assert!(needs("pick:-added").added);
    // The lengths and the file's properties are in the fields
    assert!(needs("sort:samplerate").fields);
    // And with the terms' own
    let both = needs("is:favorite-album sort:plays");
    assert!(both.favorite_albums && both.stats);
    // Only a rule's
    assert!(!rule("is:favorite").needs().stats);
}

#[test]
fn year_sorts_as_recorded() {
    assert_eq!(
        rule("sort:year pick:-YEAR").directives(),
        rule("sort:recorded pick:-recorded").directives()
    );
    assert_eq!(rule("sort:year").to_text(), "sort:recorded by:work");
    assert_eq!(rule("pick:original").to_text(), "pick:original by:work");
}

#[test]
fn a_random_order_only_goes_last_and_one_way() {
    for text in [
        "sort:random",
        "pick:shuffle",
        "sort:-added,shuffle",
        "sort:album sort:random",
        "pick:album,random sort:shuffle",
    ] {
        assert!(rule(text).problems().is_empty(), "{text}");
    }
    for (text, directive) in [
        // Nothing would be left for the keys after it to order
        ("sort:random,album", "sort"),
        ("pick:shuffle,-plays", "pick"),
        ("sort:shuffle sort:album", "sort"),
        ("sort:random,random", "sort"),
        // Nor is there another way round
        ("sort:-random", "sort"),
        ("pick:album,-shuffle", "pick"),
    ] {
        assert_eq!(
            kinds(&rule(text)),
            [ProblemKind::BadDirective(directive)],
            "{text}"
        );
    }
}

#[test]
fn every_unit_is_written_out() {
    for (text, unit) in [
        ("by:work", Unit::Work),
        ("by:album", Unit::Album),
        ("by:track", Unit::Track),
        ("by:whole-album", Unit::WholeAlbum),
        ("by:Whole-Work", Unit::WholeWork),
    ] {
        let query = rule(text);
        assert!(query.problems().is_empty(), "{text}");
        assert_eq!(query.directives().by, unit, "{text}");
    }
    // Without `by:`, it's by work, and the text says so, so that the
    // default can change without changing what a saved rule means
    assert_eq!(rule("bach").directives().by, Unit::Work);
    assert_eq!(rule("bach").to_text(), "bach by:work");
    assert_eq!(rule("").to_text(), "by:work");
    // The last one counts, as for `limit:`
    assert_eq!(
        rule("by:album by:whole-work").directives().by,
        Unit::WholeWork
    );
}

// Every kind of node, as a rule could be written, and every unit; the
// first has no `by:`
const CORPUS: [&str; 25] = [
    "bach",
    "\"ach gott\" OR handel",
    "\"12\\\" version\" \"\\\\\"",
    "title:\"12\\\"\" composer:=\"a \\\"b\\\"\"",
    "a OR b c",
    "(a OR b) c",
    "-(a b) -c",
    "composer:Bach year:<1990",
    "composer:!=bach",
    "title:\"Re: x\" \"re:x\"",
    "performer:==\"reinhard goebel\"",
    "year:1980..1990 length:>=5min",
    "released:-30d recorded:..1950",
    "catalog:bwv1046..1051 catalog:op2",
    "path:bach/cantatas path:/music",
    "has:composer -has:work is:live is:favorite",
    "composer:(bach OR handel)",
    "\"-live\" \">2000\"",
    "title:\"=x\" title:\"(x)\"",
    "bach sort:-released,album pick:random limit:1h30min by:work",
    "composer:bach is:favorite-album sort:-added limit:20 by:whole-album",
    "pick:played,shuffle limit:2h by:whole-work",
    "has:played pick:-played limit:100 sort:year,-plays by:track",
    "plays@-26w:3.. -plays@-1m:0 sort:-plays@-1y,played pick:-plays@-52w limit:5 by:track",
    "pick:shuffle per:composer=2 limit:2h by:whole-work",
];

#[test]
fn print_then_parse_is_identity() {
    for text in CORPUS {
        let query = rule(text);
        assert!(
            query.problems().is_empty(),
            "{text}: {:?}",
            query.problems()
        );
        let printed = query.to_text();
        let again = rule(&printed);
        assert!(
            again.problems().is_empty(),
            "{printed}: {:?}",
            again.problems()
        );
        assert_eq!(again.root, query.root, "{text} -> {printed}");
        assert_eq!(again.directives, query.directives, "{text} -> {printed}");
        // And printing is stable
        assert_eq!(again.to_text(), printed, "{text}");
    }
    assert_eq!(rule("Composer:==Bach").to_text(), "composer:=Bach by:work");
    assert_eq!(rule("year:<>1980").to_text(), "-year:=1980 by:work");
}

// Open as a Search puts a rule's terms in the album search, where they
// must find what they find in the rule
#[test]
fn the_terms_of_a_rule_read_the_same_as_a_search() {
    for text in CORPUS {
        let rule = rule(text);
        let terms = rule.terms_text();
        let searched = search(&terms);
        assert!(
            searched.problems().is_empty(),
            "{terms}: {:?}",
            searched.problems()
        );
        assert_eq!(searched.root, rule.root, "{text} -> {terms}");
        assert!(
            !terms.contains("by:") && !terms.contains("sort:"),
            "{terms}"
        );
    }
    assert_eq!(rule("by:album").terms_text(), "");
}

// Searches that a search box takes as they are, though a rule wouldn't
const LENIENT: [&str; 29] = [
    "12\" version",
    "title:12\"",
    "(7\" mix)",
    "12\" \"extended mix\"",
    "Composer: Bach",
    "composer:==Bach",
    "a AND b",
    "NOT a",
    "--a",
    "a )",
    "a -",
    "a OR",
    "OR a",
    "(a",
    "„Ach Gott“",
    "Re: x",
    "composr:bach",
    "bach*",
    "title:a?",
    "@x [x]",
    "!",
    ">2000",
    "\"unclosed",
    "bach composer:",
    "year:19",
    "length:3:",
    "bach year:1985..19",
    "sort:-plays bach limit:10",
    "composer:(bach OR handel) year:(<1960 OR >1980)",
];

// So that a search can be saved as a smart playlist: what a search box
// finds is what the rule printed from it finds
#[test]
fn every_search_without_an_error_is_a_rule() {
    let deep = [
        format!("{}bach{}", "(".repeat(100), ")".repeat(100)),
        format!("{}bach", "-".repeat(101)),
    ];
    let texts = CORPUS
        .iter()
        .chain(&LENIENT)
        .copied()
        .chain(deep.iter().map(String::as_str));
    for text in texts {
        let search = search(text);
        assert!(!search.has_errors(), "{text}: {:?}", search.problems());
        let printed = search.to_text();
        let rule = rule(&printed);
        assert!(
            rule.problems().is_empty(),
            "{text} -> {printed}: {:?}",
            rule.problems()
        );
        assert_eq!(rule.root, search.root, "{text} -> {printed}");
        // A search ignores the directives
        assert_eq!(*rule.directives(), Directives::default(), "{text}");
    }
    // But for the one term a search takes that a rule refuses, see
    // `is_missing_is_only_for_the_queue()`
    let missing = search("bach is:missing");
    assert!(!missing.has_errors());
    assert_eq!(
        kinds(&rule(&missing.to_text())),
        [ProblemKind::MissingInRule]
    );
}

// Save Search as Smart Playlist… joins the search with the picks as
// queries, so that each keeps its meaning in the rule
#[test]
fn a_search_joined_with_terms_keeps_its_meaning() {
    let bach = Query::equals(Field::Composer, "Johann Sebastian Bach");
    let joined = |search_text: &str| {
        let text = Query::rule_of_all(&[search(search_text), bach.clone()], Unit::Track);
        let again = rule(&text);
        assert!(
            again.problems().is_empty(),
            "{text}: {:?}",
            again.problems()
        );
        // As a rule prints it
        assert_eq!(again.to_text(), text);
        text
    };
    // An OR keeps its parentheses, which the texts joined would lose
    assert_eq!(
        joined("a OR b"),
        "(a OR b) composer:=\"Johann Sebastian Bach\" by:track"
    );
    assert_eq!(
        rule(&joined("a OR b")).root,
        Node::And(vec![
            Node::Or(vec![word("a"), word("b")]),
            bach.root.clone(),
        ])
    );
    // Terms are put side by side, a search of nothing adds nothing, and the
    // directives a search ignores are left out
    assert_eq!(
        joined("a -b"),
        "a -b composer:=\"Johann Sebastian Bach\" by:track"
    );
    assert_eq!(joined(""), "composer:=\"Johann Sebastian Bach\" by:track");
    assert_eq!(
        joined("sort:-plays a limit:10"),
        "a composer:=\"Johann Sebastian Bach\" by:track"
    );

    // The names picked are taken as they are, with what a rule would read
    // as syntax quoted
    for name in [
        "Ensemble \"Les Éléments\"",
        "back\\slash",
        "AC/DC",
        "Who? [live]",
        "=x",
        "OR",
        "a (b)",
        "Café: Live",
    ] {
        let term = Query::equals(Field::Performer, name);
        assert!(term.problems().is_empty(), "{name}: {:?}", term.problems());
        let text = Query::rule_of_all(
            &[search("x"), term.clone(), Query::flag(IsFlag::Favorite)],
            Unit::WholeAlbum,
        );
        let again = rule(&text);
        assert!(
            again.problems().is_empty(),
            "{text}: {:?}",
            again.problems()
        );
        assert_eq!(
            again.root,
            Node::And(vec![word("x"), term.root, Node::Is(IsFlag::Favorite)]),
            "{name}: {text}"
        );
        assert_eq!(again.directives().by, Unit::WholeAlbum);
    }
    assert_eq!(
        Query::rule_of_all(
            &[Query::flag(IsFlag::FavoriteWork), Query::has(Field::Work)],
            Unit::WholeWork
        ),
        "is:favorite-work has:work by:whole-work"
    );
}

#[test]
fn rule_and_search_parse_agree_on_valid_text() {
    for text in CORPUS {
        let rule = rule(text);
        let search = search(text);
        assert_eq!(search.root, rule.root, "{text}");
    }
}

#[test]
fn queries_say_what_they_need() {
    assert_eq!(
        search("bach").needs(),
        Needs {
            search_key: true,
            ..Needs::default()
        }
    );
    let needs = search("composer:bach path:x is:favorite").needs();
    assert!(needs.fields && needs.path && needs.favorites && !needs.search_key);
    assert_eq!(search("is:missing").needs(), Needs::default());
}

#[test]
fn every_problem_has_a_message() {
    for text in [
        "year:abc",
        "released:x",
        "length:x",
        "catalog:x",
        "title:<x",
        "year:2..1 x",
        "is:x",
        "has:x",
        "composer:(title:x)",
        "composer::x",
        "!",
        ">2",
        "composr:x",
        "sort:x",
        "sort:-random",
        "limit:x",
        "by:x",
        "is:missing",
    ] {
        for problem in search(text).problems().iter().chain(rule(text).problems()) {
            assert!(!problem.message().is_empty(), "{text}");
            assert!(
                !problem.message().contains('{'),
                "{text}: {}",
                problem.message()
            );
        }
    }
}

#[test]
fn names_are_told_apart_and_described() {
    let names: Vec<&str> = parser::Name::all().collect();
    let unique: std::collections::HashSet<&str> = names.iter().copied().collect();
    assert_eq!(unique.len(), names.len());
    for name in names {
        assert!(
            parser::Name::parse(&name.to_uppercase()).is_some(),
            "{name}"
        );
    }
    for field in Field::ALL {
        assert_eq!(Field::from_name(&field.name().to_uppercase()), Some(field));
        assert!(!field.description().is_empty());
    }
    for flag in IsFlag::ALL {
        assert_eq!(IsFlag::from_name(flag.name()), Some(flag));
        assert!(!flag.description().is_empty());
    }
}

#[test]
fn fields_from_the_library_and_the_play_stats() {
    const DAY: i64 = 24 * 60 * 60;
    let candidate = Candidate {
        added: Some(NOW.now - 10 * DAY),
        played: Some(NOW.now - 70 * DAY),
        favorited: Some(NOW.now - DAY),
        plays: Some(5),
        favorite_album: true,
        ..Default::default()
    };
    assert!(finds("added:-30d", &candidate));
    assert!(!finds("added:-7d", &candidate));
    assert!(finds("added:<-7d", &candidate));
    assert!(finds("played:<-61d plays:3..", &candidate));
    assert!(finds("favorited:-2d", &candidate));
    assert!(finds("is:favorite-album -is:favorite-work", &candidate));
    // A track never heard has no plays and wasn't played
    let never = Candidate {
        plays: Some(0),
        ..Default::default()
    };
    assert!(finds("plays:0 -has:played -has:plays", &never));
    assert!(!finds("played:..2030", &never));
    assert!(finds("-played:2026", &never));
    let needs = search("plays:3 added:-1y is:favorite-work favorited:2026").needs();
    assert!(needs.stats && needs.added && needs.favorite_works && needs.favorites);
    assert!(!needs.fields && !needs.search_key);
}

// `plays@-26w:` counts the plays of a time back from now, from the moment
// it starts, as `plays:` counts them all
#[test]
fn plays_are_counted_in_a_time_back_from_now() {
    const DAY: i64 = 24 * 60 * 60;
    let listens = [
        NOW.now - 200 * DAY,
        NOW.now - 100 * DAY,
        NOW.now - 10 * DAY,
        NOW.now - DAY,
    ];
    let candidate = Candidate {
        plays: Some(7),
        listens: &listens,
        ..Default::default()
    };
    assert!(finds("plays@-26w:3", &candidate));
    assert!(finds("plays@-1m:2 plays@-2d:1 plays@-1y:4", &candidate));
    assert!(finds("plays@-1w:<2 plays:7", &candidate));
    assert!(finds("plays@-15d:2..", &candidate));
    assert!(finds("plays@-1d:1", &candidate));
    // A listen that ended as the time starts counts, one before it doesn't
    let edge = [NOW.now - 7 * DAY];
    let at_edge = Candidate {
        listens: &edge,
        ..Default::default()
    };
    assert!(finds("plays@-1w:1", &at_edge));
    assert!(finds("plays@-6d:0", &at_edge));
    // Never heard
    assert!(finds("plays@-1y:0 -plays@-1y:1..", &Candidate::default()));
    // It needs the listens, not the totals
    let needs = search("plays@-26w:3").needs();
    assert!(needs.listens && !needs.stats);
    let needs = rule("pick:-plays@-26w limit:3").rule_needs();
    assert!(needs.listens && !needs.stats);
    // Either way a play counts, and the one going on is saved first
    for text in [
        "plays@-26w:3",
        "sort:plays@-1w",
        "plays:3..",
        "played:..2024",
    ] {
        assert!(rule(text).rule_needs().any_plays(), "{text}");
    }
    assert!(!rule("composer:bach sort:added").rule_needs().any_plays());
}

#[test]
fn only_plays_takes_a_time_of_a_year_at_most() {
    for text in [
        "plays@-2y:1",
        "plays@-53w:1",
        "plays@-13m:1",
        "plays@-366d:1",
        "plays@-0d:1",
        "plays@abc:1",
        "plays@:1",
        "plays@2026:1",
    ] {
        assert_eq!(kinds(&search(text)), [ProblemKind::BadPeriod], "{text}");
        assert_eq!(kinds(&rule(text)), [ProblemKind::BadPeriod], "{text}");
        assert!(search(text).has_errors(), "{text}");
    }
    for text in [
        "plays@-1y:1",
        "plays@-12m:1",
        "plays@-52w:1",
        "plays@-365d:1",
    ] {
        assert!(rule(text).problems().is_empty(), "{text}");
    }
    assert_eq!(
        kinds(&rule("played@-1m:-1w")),
        [ProblemKind::PeriodNotTaken(Field::Played)]
    );
    assert!(search("added@-1m:-1w").has_errors());
    assert_eq!(
        kinds(&rule("has:plays@-1m")),
        [ProblemKind::UnknownField("plays@-1m".to_string())]
    );
    // Text with an `@` before a colon that isn't a field's is text, as it
    // was
    assert_eq!(search("re@x:y").root, word("re@x:y"));
    assert_eq!(
        kinds(&rule("re@x:y")),
        [ProblemKind::ReservedCharacter('@')]
    );
    // Being typed
    assert_eq!(search("plays@-2").root, word("plays@-2"));
    assert_eq!(kinds(&rule("plays@-26w:")), [ProblemKind::Incomplete]);
    // A field before it doesn't take it as its value
    assert_eq!(
        kinds(&rule("composer: plays@-1m:3")),
        [ProblemKind::Incomplete]
    );
    assert!(matches!(
        search("composer: plays@-1m:3").root,
        Node::Term(_)
    ));
}

#[test]
fn sort_and_pick_take_the_plays_of_a_time() {
    let query = rule("sort:-plays@-26w,played pick:plays@-1m by:track");
    assert!(query.problems().is_empty(), "{:?}", query.problems());
    let directives = query.directives();
    assert!(matches!(
        directives.sort[..],
        [
            SortKey {
                by: SortBy::PlaysSince(_),
                descending: true
            },
            SortKey {
                by: SortBy::Field(Field::Played),
                descending: false
            }
        ]
    ));
    assert_eq!(directives.pick[0].by.name(), "plays@-1m");
    for text in [
        "sort:plays@-2y",
        "sort:played@-1m",
        "sort:-plays@x",
        "sort:plays@",
    ] {
        assert_eq!(
            kinds(&rule(text)),
            [ProblemKind::BadDirective("sort")],
            "{text}"
        );
    }
}

// `per:` takes a key, and how many of each with `=`; it's printed with the
// other directives, and makes a rule a limited one
#[test]
fn per_takes_a_key_and_how_many_of_each() {
    let per = |text: &str| rule(text).directives().per;
    assert_eq!(
        per("per:composer"),
        Some(Per {
            key: PerKey::Composer,
            count: 1
        })
    );
    assert_eq!(
        per("per:AlbumArtist=3"),
        Some(Per {
            key: PerKey::AlbumArtist,
            count: 3
        })
    );
    assert_eq!(
        rule("per:composer=1 by:track").to_text(),
        "per:composer by:track"
    );
    assert_eq!(
        rule("limit:3 per:work=2 pick:-plays").to_text(),
        "pick:-plays per:work=2 limit:3 by:work"
    );
    for text in [
        "per:genre",
        "per:composer=0",
        "per:composer=x",
        "per:",
        "per:album=1001",
    ] {
        assert_eq!(
            kinds(&rule(text)),
            [ProblemKind::BadDirective("per")],
            "{text}"
        );
    }
    assert!(rule("per:artist").directives().is_limited());
    assert!(rule("limit:2").directives().is_limited());
    assert!(!rule("sort:album").directives().is_limited());
    assert_eq!(
        kinds(&search("bach per:composer")),
        [ProblemKind::DirectiveInSearch]
    );
}

// Rules as syntax 1 saved them, `CORPUS` and the old name of `catalog:`,
// which must keep what they mean: each prints as it did, but for the
// fields that syntax 2 renamed
const SYNTAX_1_RULES: [&str; 28] = [
    "bach by:work",
    "\"ach gott\" OR handel by:work",
    "\"12\\\" version\" \"\\\\\" by:work",
    "title:\"12\\\"\" composer:=\"a \\\"b\\\"\" by:work",
    "a OR b c by:work",
    "(a OR b) c by:work",
    "-(a b) -c by:work",
    "composer:Bach year:<1990 by:work",
    "-composer:=bach by:work",
    "title:\"Re: x\" \"re:x\" by:work",
    "performer:=\"reinhard goebel\" by:work",
    "year:1980..1990 length:>=5min by:work",
    "released:-30d recorded:..1950 by:work",
    "catalogue:bwv1046..1051 catalogue:op2 by:work",
    "path:bach/cantatas path:/music by:work",
    "has:composer -has:work is:live is:favorite by:work",
    "composer:bach OR composer:handel by:work",
    "\"-live\" \">2000\" by:work",
    "title:\"=x\" title:\"(x)\" by:work",
    "bach sort:-released,album pick:random limit:1h30min by:work",
    "composer:bach is:favorite-album sort:-added limit:20 by:whole-album",
    "pick:played,shuffle limit:2h by:whole-work",
    "has:played sort:recorded,-plays pick:-played limit:100 by:track",
    "plays@-26w:3.. -plays@-1m:0 sort:-plays@-1y,played pick:-plays@-52w limit:5 by:track",
    "pick:shuffle per:composer=2 limit:2h by:whole-work",
    "has:catalogue -catalogue:op2 by:work",
    "(catalogue:bwv1047 OR catalogue:op27) composer:bach by:work",
    "title:catalogue CATALOGUE:k331 by:album",
];

#[test]
fn rules_saved_in_syntax_1_keep_their_meaning() {
    for text in SYNTAX_1_RULES {
        let query = rule(text);
        assert!(
            query.problems().is_empty(),
            "{text}: {:?}",
            query.problems()
        );
        assert_eq!(syntax_of(text), 1, "{text}");
        // `catalogue:` and `has:catalogue` are `catalog:` and `has:catalog`
        // now, but not the value of `title:catalogue`
        let renamed = text
            .replace("catalogue:", "catalog:")
            .replace("CATALOGUE:", "catalog:")
            .replace("has:catalogue", "has:catalog");
        assert_eq!(query.to_text(), renamed, "{text}");
        assert_eq!(rule(&renamed), query, "{text}");
    }
}

#[test]
fn a_fields_old_name_is_read_but_never_written_or_hinted() {
    for (old, new) in [
        ("catalogue:bwv1047", "catalog:bwv1047"),
        ("CATALOGUE:bwv1047", "catalog:bwv1047"),
        ("has:catalogue", "has:catalog"),
        ("-catalogue:(bwv1047 OR op27)", "-catalog:(bwv1047 OR op27)"),
    ] {
        assert_eq!(search(old), search(new), "{old}");
        assert_eq!(rule(old), rule(new), "{old}");
        assert!(rule(old).problems().is_empty(), "{old}");
    }
    assert_eq!(
        rule("catalogue:bwv1047").to_text(),
        "catalog:bwv1047 by:work"
    );
    assert!(parser::Name::all().all(|name| name != "catalogue"));
    assert_eq!(
        kinds(&search("catalogu:bwv1047")),
        [ProblemKind::DidYouMean {
            typed: "catalogu".to_string(),
            field: "catalog",
        }]
    );
}

#[test]
fn a_rule_needs_syntax_2_only_where_it_spells_a_new_name() {
    const { assert!(SYNTAX_VERSION >= 2) };
    for text in [
        "catalog:bwv1047",
        "-catalog:bwv1047",
        "catalog:(bwv1047 OR op27)",
        "has:catalog",
        "-has:catalog",
        "CATALOG:bwv1047",
        "composer:bach catalogue:op2 catalog:bwv sort:year by:album",
    ] {
        assert_eq!(syntax_of(text), 2, "{text}");
    }
    for text in [
        "",
        "bach",
        "catalog",
        "title:catalog",
        "\"catalog:bwv1047\"",
        "catalogue:bwv1047",
        "has:catalogue",
        "composer:catalog",
    ] {
        assert_eq!(syntax_of(text), 1, "{text}");
    }
}

// Each name that a rule can spell, so that one a later syntax adds or
// renames gets that syntax on saving, whatever the name is
#[test]
fn a_rule_needs_the_syntax_that_brought_in_each_name_it_spells() {
    let mut rules: Vec<(String, u32)> = Vec::new();
    for field in Field::ALL {
        rules.push((format!("has:{}", field.name()), field.since()));
        rules.push((format!("{}:x", field.name()), field.since()));
        if let Some((SortBy::Field(_), since)) = SortBy::from_name(field.name()) {
            let syntax = since.max(Directive::Sort.since());
            rules.push((format!("sort:{}", field.name()), syntax));
        }
    }
    for (old, _, since) in Field::OLD_NAMES {
        rules.push((format!("has:{old}"), since));
    }
    for flag in IsFlag::ALL {
        rules.push((format!("is:{}", flag.name()), flag.since()));
    }
    for by in SortBy::NAMED {
        let syntax = by.since().max(Directive::Sort.since());
        rules.push((format!("sort:{}", by.name()), syntax));
        let syntax = by.since().max(Directive::Pick.since());
        rules.push((format!("pick:{}", by.name()), syntax));
    }
    rules.push((
        "sort:plays@-26w".to_string(),
        SortBy::from_name("plays@-26w").unwrap().1,
    ));
    for key in PerKey::ALL {
        let syntax = key.since().max(Directive::Per.since());
        rules.push((format!("per:{}", key.name()), syntax));
    }
    rules.push(("limit:10".to_string(), Directive::Limit.since()));
    for unit in Unit::ALL {
        let syntax = unit.since().max(Directive::By.since());
        rules.push((format!("by:{}", unit.name()), syntax));
    }
    for (text, since) in rules {
        assert!((1..=SYNTAX_VERSION).contains(&since), "{text}: {since}");
        assert_eq!(syntax_of(&text), since, "{text}");
    }
}
