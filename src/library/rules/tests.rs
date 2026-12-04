// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    os::unix::ffi::OsStrExt,
    sync::Arc,
};

use gtk::gio::{self, prelude::FileExt};
use rand::{SeedableRng, rngs::StdRng};

use super::*;
use crate::{
    library::tests::tagged_wav_with,
    library_view::{LibraryItems, search_rule},
    play_stats::{SearchStats, TrackStats},
};

const NOW: i64 = 1_800_000_000;
const DAY: i64 = 24 * 60 * 60;

// A track of the library, as a rule reads it
#[derive(Clone)]
struct Row {
    path: String,
    // Its album's id and title; none for a track without an album tag,
    // which goes by its folder
    album: String,
    tagged: bool,
    track: u32,
    artist: Option<String>,
    // The key and the name of its work, and the place of the movement in
    // it, with the performers who tell two recordings apart
    work: Option<(&'static str, &'static str, &'static str)>,
    performers: Option<String>,
    added: i64,
    length: Option<u64>,
    // The text of its tags, which plain words are searched in
    search: String,
    recorded: &'static str,
    // More lines of its fields, past its length
    fields: String,
}

impl Row {
    // Track `track` of an album, in the album's folder, found by "all" and
    // by its name, e.g. "a2" for the second of album A
    fn new(album: &str, track: u32) -> Self {
        Self {
            path: format!("/music/{album}/{track:02}.flac"),
            album: album.to_string(),
            tagged: true,
            track,
            artist: None,
            work: None,
            performers: None,
            added: 0,
            length: Some(100),
            search: format!("all {}{track}", album.to_lowercase()),
            recorded: "",
            fields: String::new(),
        }
    }

    fn with(mut self, change: impl FnOnce(&mut Self)) -> Self {
        change(&mut self);
        self
    }

    // A movement of a work, played by `performer`
    fn movement(self, work: &'static str, place: &'static str, performer: &str) -> Self {
        let performers = format!(
            "\n{key}\ts\t{performer}\t{performer}\tpiano\n",
            key = performer.to_lowercase()
        );
        self.with(|row| {
            row.work = Some((work, work, place));
            row.performers = Some(performers);
            row.fields.push_str("is\tmovement\n");
            row.search.push(' ');
            row.search.push_str(work);
        })
    }

    fn found_by(self, word: &str) -> Self {
        self.with(|row| {
            row.search.push(' ');
            row.search.push_str(word);
        })
    }

    fn title(&self) -> String {
        format!("{} {}", self.album, self.track)
    }
}

fn insert(conn: &rusqlite::Connection, rows: &[Row]) {
    for row in rows {
        let fields = match row.length {
            Some(length) => format!("{}ln\t{length}\n", row.fields),
            None => row.fields.clone(),
        };
        let (work_key, work, order) = match row.work {
            Some((key, name, place)) => (Some(key), Some(name), Some(place)),
            None => (None, None, None),
        };
        let recorded = TagDate::parse(row.recorded).map(TagDate::sort_text);
        let heading = work.map_or_else(|| row.title(), ToString::to_string);
        conn.execute(
            "INSERT INTO tracks (path, file, mtime, ctime, size, added, album_id, album,
                                 artist, track, title, search, work_key, work,
                                 movement_order, performers, fields, recorded_sort_date,
                                 sort_album, sort_shown_album, sort_artist, sort_work_key,
                                 sort_work_name, sort_heading)
             VALUES (?1, ?1, 0, 0, 0, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     ?4, ?3, ?5, ?15, ?16, ?16)",
            rusqlite::params![
                row.path.as_bytes(),
                row.added,
                row.album,
                row.tagged.then_some(&row.album),
                row.artist,
                row.track,
                row.title(),
                row.search,
                work_key,
                work,
                order,
                row.performers,
                fields,
                recorded,
                work_key.map_or_else(|| row.title().to_lowercase(), ToString::to_string),
                heading,
            ],
        )
        .unwrap();
    }
}

fn library(rows: &[Row]) -> rusqlite::Connection {
    let conn = crate::library::tests::test_db();
    insert(&conn, rows);
    conn
}

fn uri(path: &str) -> String {
    gio::File::for_path(path).uri().to_string()
}

// The play stats of the tests: how many times each track was played, and
// when it was last heard, by its path; its plays ended 30 days apart, the
// last as it was last heard
fn heard(tracks: &[(&Row, u32, i64)]) {
    let stats = SearchStats {
        heard: tracks
            .iter()
            .map(|(row, plays, last_heard)| {
                let stats = TrackStats {
                    plays: *plays,
                    last_heard: *last_heard,
                };
                (uri(&row.path), stats)
            })
            .collect(),
        listens: tracks
            .iter()
            .map(|(row, plays, last_heard)| {
                let listens = (0..i64::from(*plays))
                    .rev()
                    .map(|before| last_heard - before * 30 * DAY)
                    .collect();
                (uri(&row.path), listens)
            })
            .collect(),
        ..Default::default()
    };
    crate::library::TEST_SEARCH_STATS.set(stats);
}

fn run_seeded(conn: &mut rusqlite::Connection, text: &str, seed: u64) -> RuleTracks {
    let query = Query::parse(text, Mode::Rule);
    assert!(!query.has_errors(), "{text}: {:?}", query.problems());
    query_rule_tracks(
        conn,
        &query,
        None,
        &[],
        Context { now: NOW },
        &mut StdRng::seed_from_u64(seed),
    )
    .unwrap()
}

fn run(conn: &mut rusqlite::Connection, text: &str) -> RuleTracks {
    run_seeded(conn, text, 0)
}

// The tracks a rule gives, by their album and number, e.g. "A2"
fn names(tracks: &RuleTracks) -> Vec<String> {
    tracks
        .paths
        .iter()
        .map(|path| {
            let album = path
                .parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy();
            let number: u32 = path.file_stem().unwrap().to_string_lossy().parse().unwrap();
            format!("{album}{number}")
        })
        .collect()
}

fn gives(conn: &mut rusqlite::Connection, text: &str) -> Vec<String> {
    names(&run(conn, text))
}

// The paths a rule gives on a library of a track at each of the `paths`,
// on an album of its own, with `stats` as the play stats, at `now`
pub(super) fn rule_paths_of(
    paths: &[PathBuf],
    stats: SearchStats,
    rule: &str,
    now: i64,
) -> Vec<PathBuf> {
    let mut conn = crate::library::tests::test_db();
    let rows: Vec<Row> = paths
        .iter()
        .map(|path| {
            Row::new("x", 1).with(|row| {
                row.path = path.to_string_lossy().into_owned();
                row.album = row.path.clone();
            })
        })
        .collect();
    insert(&conn, &rows);
    crate::library::TEST_SEARCH_STATS.set(stats);
    let query = Query::parse(rule, Mode::Rule);
    assert!(!query.has_errors(), "{rule}: {:?}", query.problems());
    let mut rng = StdRng::seed_from_u64(0);
    query_rule_tracks(&mut conn, &query, None, &[], Context { now }, &mut rng)
        .unwrap()
        .paths
}

// Album A has two recordings of a partita, the first by X and the second
// by Y, and a track of no work; album B has two tracks of no work
fn two_recordings() -> Vec<Row> {
    vec![
        Row::new("A", 1).movement("partita", "1", "X"),
        Row::new("A", 2)
            .movement("partita", "2", "X")
            .found_by("match"),
        Row::new("A", 3).movement("partita", "1", "Y"),
        Row::new("A", 4).movement("partita", "2", "Y"),
        Row::new("A", 5).found_by("match"),
        Row::new("B", 1),
        Row::new("B", 2).found_by("match"),
    ]
}

#[test]
fn each_unit_takes_its_tracks() {
    let mut conn = library(&two_recordings());
    for (by, tracks, units) in [
        ("track", vec!["A2", "A5", "B2"], 3),
        ("album", vec!["A2", "A5", "B2"], 2),
        (
            "whole-album",
            vec!["A1", "A2", "A3", "A4", "A5", "B1", "B2"],
            2,
        ),
        // A track that isn't part of a work is a unit of its own
        ("work", vec!["A2", "A5", "B2"], 3),
        // A whole recording, though only one of its tracks matches, and
        // not the other recording of the work on the album
        ("whole-work", vec!["A1", "A2", "A5", "B2"], 3),
    ] {
        let found = run(&mut conn, &format!("match by:{by}"));
        assert_eq!(names(&found), tracks, "{by}");
        assert_eq!(found.matched_units, units, "{by}");
        assert_eq!(found.units, units, "{by}");
    }
    // The second recording is a unit of its own
    let second = run(&mut conn, "a3 by:whole-work");
    assert_eq!(names(&second), ["A3", "A4"]);
    assert_eq!(second.matched_units, 1);
    let both = run(&mut conn, "partita by:whole-work limit:1");
    assert_eq!(names(&both), ["A1", "A2"]);
    assert_eq!(both.matched_units, 2);
    // The default is by work
    assert_eq!(gives(&mut conn, "match"), gives(&mut conn, "match by:work"));
}

// What the editor says a rule finds: the units that are recordings of
// works, apart from the tracks on their own, and the names of the first
// units, as the pages show them
#[test]
fn a_rule_counts_its_works_and_names_its_first_units() {
    let mut conn = library(&two_recordings());
    for (by, works, names) in [
        ("track", 0, vec!["A 2", "A 5", "B 2"]),
        ("album", 0, vec!["A", "B"]),
        ("whole-album", 0, vec!["A", "B"]),
        ("work", 1, vec!["partita", "A 5", "B 2"]),
        ("whole-work", 1, vec!["partita", "A 5", "B 2"]),
    ] {
        let found = run(&mut conn, &format!("match by:{by}"));
        assert_eq!((found.works, found.matched_works), (works, works), "{by}");
        assert_eq!(found.names, names, "{by}");
    }
    // In the order they play, the first few, and the works among the units
    // the limit keeps
    let found = run(&mut conn, "all sort:-album limit:2 by:work");
    assert_eq!(found.names, ["B 1", "B 2"]);
    assert_eq!((found.works, found.matched_works), (0, 2));
    let found = run(&mut conn, "all sort:-album by:track");
    assert_eq!(found.names, ["B 1", "B 2", "A 1"]);
    // A track without a title in its tags goes by its heading, which for a
    // track that isn't a movement is the title from its file's name
    conn.execute(
        "UPDATE tracks SET title = NULL, sort_heading = '05' WHERE title = 'A 5'",
        [],
    )
    .unwrap();
    assert_eq!(run(&mut conn, "a5 by:track").names, ["05"]);
}

#[test]
fn a_library_without_works_gives_its_tracks_one_by_one() {
    let mut conn = library(&[Row::new("A", 1), Row::new("A", 2), Row::new("B", 1)]);
    let found = run(&mut conn, "all");
    assert_eq!(names(&found), ["A1", "A2", "B1"]);
    assert_eq!(found.matched_units, 3);
    // And an empty rule is every track
    assert_eq!(run(&mut conn, ""), found);
}

#[test]
fn a_limit_takes_the_units_in_the_order_they_are_picked() {
    let lengths = [("A", 300), ("B", 200), ("C", 100), ("D", 50)];
    let rows: Vec<Row> = lengths
        .iter()
        .map(|&(album, length)| Row::new(album, 1).with(|row| row.length = Some(length)))
        .collect();
    let mut conn = library(&rows);
    assert_eq!(gives(&mut conn, "limit:2 by:track"), ["A1", "B1"]);
    let found = run(&mut conn, "limit:10min by:track");
    assert_eq!(names(&found), ["A1", "B1", "C1"]);
    assert_eq!(found.length, 600);
    assert_eq!((found.units, found.matched_units), (3, 4));
    // A unit that doesn't fit in what's left is passed over, and a shorter
    // one after it is still taken
    assert_eq!(gives(&mut conn, "limit:4min by:track"), ["B1"]);
    assert_eq!(gives(&mut conn, "limit:4min10s by:track"), ["B1", "D1"]);
    // When none fits, the first alone
    assert_eq!(gives(&mut conn, "limit:40s by:track"), ["A1"]);
    assert_eq!(gives(&mut conn, "limit:40s pick:length by:track"), ["D1"]);
}

// The names of the tracks a rule gives without the units that have one of
// `had`, see `rule_tracks_lacking()`
fn lacking(conn: &mut rusqlite::Connection, text: &str, had: &[PathBuf]) -> Vec<String> {
    lacking_with_stats(conn, text, had, &[])
}

// The same, with plays.db keeping something by `stat_uris`
fn lacking_with_stats(
    conn: &mut rusqlite::Connection,
    text: &str,
    had: &[PathBuf],
    stat_uris: &[String],
) -> Vec<String> {
    let tracks = query_rule_tracks_lacking(
        conn,
        &Query::parse(text, Mode::Rule),
        None,
        &[],
        Lacked {
            had: &had.iter().cloned().collect(),
            stat_uris,
        },
        Context { now: NOW },
        &mut StdRng::seed_from_u64(0),
    )
    .unwrap();
    names(&tracks)
}

// An endless smart playlist picks again among the units the queue doesn't
// have, before the limit, which would give the same ones again; a whole
// unit with one of its tracks in the queue is left out
#[test]
fn more_tracks_are_picked_among_those_the_queue_lacks() {
    let rows = [
        Row::new("A", 1),
        Row::new("A", 2),
        Row::new("B", 1),
        Row::new("C", 1),
        Row::new("D", 1),
    ];
    let mut conn = library(&rows);
    let lacking = |conn: &mut rusqlite::Connection, text: &str, had: &[&Row]| {
        let had: Vec<PathBuf> = had.iter().map(|row| PathBuf::from(&row.path)).collect();
        lacking(conn, text, &had)
    };
    assert_eq!(
        gives(&mut conn, "limit:2 by:whole-album"),
        ["A1", "A2", "B1"]
    );
    assert_eq!(
        lacking(&mut conn, "limit:2 by:whole-album", &[&rows[0], &rows[2]]),
        ["C1", "D1"]
    );
    // One track of A in the queue leaves A out whole
    assert_eq!(
        lacking(&mut conn, "limit:1 by:whole-album", &[&rows[1]]),
        ["B1"]
    );
    // By track, the other track of A is still there to pick
    assert_eq!(lacking(&mut conn, "limit:1 by:track", &[&rows[0]]), ["A2"]);
    // Nothing left
    assert!(
        lacking(
            &mut conn,
            "by:whole-album",
            &rows.iter().collect::<Vec<_>>()
        )
        .is_empty()
    );
}

// A file of the queue that the scan found renamed, before the renames are
// followed, is under its new path in the library and its old one in the
// queue: its unit is left out as if the queue had it under its new path,
// before the limit, which would otherwise go to a unit the queue has, and
// bring in the rest of its album
#[test]
fn a_unit_with_a_renamed_file_of_the_queue_is_lacked_by_its_new_path() {
    let rows = [Row::new("A", 1), Row::new("A", 2), Row::new("B", 1)];
    let mut conn = library(&rows);
    // The old path is in a folder of the test's own, as the lookup looks
    // at whether the file is still there; the new one is only looked at
    // through `TEST_IDENTITIES`
    let dir = crate::library::tests::test_dir("lacked-renamed");
    let old = dir.join("old/01.flac");
    let new = PathBuf::from(&rows[0].path);
    for path in [&old, &new] {
        conn.execute(
            "INSERT INTO seen_files (path, inode, created) VALUES (?1, 7, 100)",
            [path.as_os_str().as_bytes()],
        )
        .unwrap();
    }
    crate::library::seen::TEST_IDENTITIES.set(Some([(new.clone(), (7, 100))].into()));
    assert_eq!(
        lacking(
            &mut conn,
            "limit:1 by:whole-album",
            std::slice::from_ref(&old)
        ),
        ["B1"]
    );
    assert_eq!(
        lacking(&mut conn, "limit:1 by:track", std::slice::from_ref(&old)),
        ["A2"]
    );
    // Not when the file at the new path doesn't have the identity, as when
    // it was replaced since
    crate::library::seen::TEST_IDENTITIES.set(Some([(new, (8, 100))].into()));
    assert_eq!(
        lacking(&mut conn, "limit:1 by:whole-album", &[old]),
        ["A1", "A2"]
    );
    crate::library::seen::TEST_IDENTITIES.set(None);

    std::fs::remove_dir_all(&dir).unwrap();
}

// A file the scan found renamed, before its play stats followed it, has
// none at its new path: a rule that reads them leaves its unit out, as it
// would take it for one never played, see `rule_tracks_lacking()`
#[test]
fn a_unit_with_a_file_whose_stats_have_not_followed_it_is_lacked() {
    let rows = [Row::new("A", 1), Row::new("A", 2), Row::new("B", 1)];
    let mut conn = library(&rows);
    let dir = crate::library::tests::test_dir("lacked-unmoved-stats");
    let old = dir.join("old/01.flac");
    let new = PathBuf::from(&rows[0].path);
    for path in [&old, &new] {
        conn.execute(
            "INSERT INTO seen_files (path, inode, created) VALUES (?1, 7, 100)",
            [path.as_os_str().as_bytes()],
        )
        .unwrap();
    }
    crate::library::seen::TEST_IDENTITIES.set(Some([(new, (7, 100))].into()));
    let stat_uris = [
        gio::File::for_path(&old).uri().to_string(),
        // A track of the library, which keeps its stats
        gio::File::for_path(&rows[2].path).uri().to_string(),
    ];
    let unplayed = |conn: &mut rusqlite::Connection, by: &str, stat_uris: &[String]| {
        lacking_with_stats(conn, &format!("plays:0 limit:1 by:{by}"), &[], stat_uris)
    };
    assert_eq!(unplayed(&mut conn, "whole-album", &stat_uris), ["B1"]);
    assert_eq!(unplayed(&mut conn, "track", &stat_uris), ["A2"]);
    // Once they followed it, plays.db has nothing at the old URI
    assert_eq!(
        unplayed(&mut conn, "whole-album", &stat_uris[1..]),
        ["A1", "A2"]
    );
    crate::library::seen::TEST_IDENTITIES.set(None);

    std::fs::remove_dir_all(&dir).unwrap();
}

// The same in the middle of the scan that found the rename, which has
// written the file's new path and not yet deleted the old one's row, as it
// does that in its last transaction
#[test]
fn a_unit_with_a_file_whose_old_row_is_still_there_is_lacked() {
    let dir = crate::library::tests::test_dir("lacked-old-row");
    let old = dir.join("old/01.flac");
    let rows = [
        Row::new("A", 1).with(|row| row.path = old.to_str().unwrap().to_string()),
        Row::new("A", 1),
        Row::new("A", 2),
        Row::new("B", 1),
    ];
    let mut conn = library(&rows);
    let new = PathBuf::from(&rows[1].path);
    for path in [&old, &new] {
        conn.execute(
            "INSERT INTO seen_files (path, inode, created) VALUES (?1, 7, 100)",
            [path.as_os_str().as_bytes()],
        )
        .unwrap();
    }
    crate::library::seen::TEST_IDENTITIES.set(Some([(new, (7, 100))].into()));
    let stat_uris = [gio::File::for_path(&old).uri().to_string()];
    assert_eq!(
        lacking_with_stats(&mut conn, "plays:0 limit:1 by:whole-album", &[], &stat_uris),
        ["B1"]
    );
    crate::library::seen::TEST_IDENTITIES.set(None);

    std::fs::remove_dir_all(&dir).unwrap();
}

// In the middle of a scan, a unit with a track it has written can lack
// others, which a later chunk writes: the queue that takes more tracks of
// an endless smart playlist leaves it out until the scan is over, as it
// would never take the rest once it has a part, see `unsettled_tracks()`.
// The new files are told by their numbers, and those read again after a
// new version of the schema by the added times kept for them
#[test]
fn a_unit_the_scan_is_writing_is_lacked_until_it_is_over() {
    let rows = [
        Row::new("A", 1),
        Row::new("B", 1),
        Row::new("C", 1).movement("sonata", "1", "X"),
        Row::new("D", 1),
    ];
    let b2 = Row::new("B", 2);
    let mut conn = library(&rows);
    let path = |row: &Row| PathBuf::from(&row.path);
    let a = [path(&rows[0])];
    let more = |conn: &mut rusqlite::Connection, by: &str, had: &[PathBuf]| {
        lacking(conn, &format!("limit:1 by:{by}"), had)
    };
    // The scan has numbered B1 and C1, in its first chunk, and not yet B2
    arrived(&conn, &[(&rows[0].path, 1)]);
    let numbering = seen::Numbering::start(&conn).unwrap();
    arrived(&conn, &[(&rows[1].path, 2), (&rows[2].path, 3)]);
    assert_eq!(more(&mut conn, "whole-album", &a), ["D1"]);
    // A track is whole, as is one that isn't part of a work
    assert_eq!(more(&mut conn, "track", &a), ["B1"]);
    assert_eq!(more(&mut conn, "work", &a), ["B1"]);
    assert_eq!(
        more(&mut conn, "work", &[path(&rows[0]), path(&rows[1])]),
        ["D1"]
    );
    // Its last chunk writes B2, and it's over
    insert(&conn, std::slice::from_ref(&b2));
    arrived(&conn, &[(&b2.path, 4)]);
    drop(numbering);
    assert_eq!(more(&mut conn, "whole-album", &a), ["B1", "B2"]);

    // After a new version of the schema, the scan reads every file again,
    // which keeps its number; the time it was added is kept until the
    // scan's last transaction
    let mut conn = library(&rows[..2]);
    conn.execute(
        "INSERT INTO added_times (file, added) VALUES (?1, 0)",
        [rows[1].path.as_bytes()],
    )
    .unwrap();
    assert!(more(&mut conn, "whole-album", &a).is_empty());
    assert_eq!(more(&mut conn, "track", &a), ["B1"]);
    conn.execute("DELETE FROM added_times", []).unwrap();
    assert_eq!(more(&mut conn, "whole-album", &a), ["B1"]);
}

// `per:` keeps at most so many units of each value of its key, in the
// order they're picked, before the limit counts them; a unit without one
// isn't counted
#[test]
fn per_keeps_at_most_so_many_units_of_each_value() {
    let by = |album: &str, artist: Option<&str>| {
        Row::new(album, 1).with(|row| row.artist = artist.map(ToString::to_string))
    };
    let rows = [
        by("A", Some("X")),
        by("B", Some("x")),
        by("C", Some("X")),
        by("D", Some("Y")),
        by("E", None),
    ];
    let mut conn = library(&rows);
    // The same artist, whatever its case
    assert_eq!(gives(&mut conn, "per:artist by:track"), ["A1", "D1", "E1"]);
    assert_eq!(
        gives(&mut conn, "per:artist=2 by:track"),
        ["A1", "B1", "D1", "E1"]
    );
    assert_eq!(
        gives(&mut conn, "per:artist=2 limit:2 by:track"),
        ["A1", "B1"]
    );
    // In the order of `pick:`, then of `sort:`
    assert_eq!(
        gives(&mut conn, "pick:-album per:artist sort:album by:track"),
        ["C1", "D1", "E1"]
    );
    assert_eq!(
        gives(&mut conn, "per:album by:track"),
        ["A1", "B1", "C1", "D1", "E1"]
    );
}

// `per:work` counts every unit by its work: a recording by its work, and
// a track or an album by its first track's. A unit that isn't part of a
// work isn't counted
#[test]
fn per_work_counts_every_unit_by_its_work() {
    let rows = [
        Row::new("A", 1).movement("sonata", "1", "X"),
        Row::new("A", 2).movement("sonata", "2", "X"),
        Row::new("A", 3).movement("sonata", "3", "X"),
        Row::new("B", 1),
        Row::new("C", 1).movement("sonata", "1", "Y"),
        Row::new("C", 2).movement("sonata", "2", "Y"),
    ];
    let mut conn = library(&rows);
    assert_eq!(gives(&mut conn, "per:work by:track"), ["A1", "B1"]);
    assert_eq!(
        gives(&mut conn, "per:work by:album"),
        ["A1", "A2", "A3", "B1"]
    );
    assert_eq!(
        gives(&mut conn, "per:work by:work"),
        ["A1", "A2", "A3", "B1"]
    );
    assert_eq!(gives(&mut conn, "per:work=2 by:track"), ["A1", "A2", "B1"]);
}

// `per:work` goes by the works of the Works page: a song that Picard links
// to one MusicBrainz work is one work, whatever its composer tags, and two
// works of one name, by the same writer, are two
#[test]
fn per_work_goes_by_the_works_of_the_works_page() {
    let music = crate::library::tests::test_dir("per-work-works-page");
    const YESTERDAY: &str = "a0a0a0a0-1111-4222-8333-444444444444";
    const INTRO_1: &str = "b0b0b0b0-1111-4222-8333-444444444444";
    const INTRO_2: &str = "c0c0c0c0-1111-4222-8333-444444444444";
    for (folder, title, composer, id) in [
        ("A", "Yesterday", "Paul McCartney", YESTERDAY),
        ("B", "Yesterday", "John Lennon; Paul McCartney", YESTERDAY),
        ("C", "Intro", "Band Member", INTRO_1),
        ("D", "Intro", "Band Member", INTRO_2),
    ] {
        tagged_wav_with(
            &music.join(folder).join("01.wav"),
            &[
                ("TIT2", title),
                ("TALB", folder),
                ("TPE1", "Some Band"),
                ("TCOM", composer),
                ("TRCK", "1"),
            ],
            &[("WORK", title), ("MusicBrainz Work Id", id)],
        );
    }
    let mut conn = crate::library::tests::test_db();
    let (sender, _receiver) = async_channel::unbounded();
    crate::library::tests::scan_roots(
        &mut conn,
        &crate::library::tests::roots_of(&[&music]),
        &sender,
    )
    .unwrap();
    std::fs::remove_dir_all(&music).unwrap();

    let works = query_works(&conn, &TrackFilter::default(), &[]).unwrap();
    assert_eq!(works.len(), 3);
    for by in ["work", "track", "album"] {
        assert_eq!(
            gives(&mut conn, &format!("yesterday per:work by:{by}")),
            ["A1"],
            "by:{by}"
        );
        assert_eq!(
            gives(&mut conn, &format!("intro per:work by:{by}")),
            ["C1", "D1"],
            "by:{by}"
        );
    }
}

// An arrangement that the Works page lists under the work it arranges is
// that work to `per:work`
#[test]
fn per_work_counts_an_arrangement_as_the_work_it_is_listed_under() {
    let music = crate::library::tests::test_dir("per-work-arrangement");
    const PARTITA: &str = "d0d0d0d0-1111-4222-8333-444444444444";
    const CATCH_ALL: &str = "e0e0e0e0-1111-4222-8333-444444444444";
    const CHACONNE: &str = "f0f0f0f0-1111-4222-8333-444444444444";
    const CHACONNE_ARRANGED: &str = "a0a0a0a0-1111-4222-8333-444444444444";
    let bach = serde_json::json!([{ "id": "24f1766e-9635-4d58-a4d4-9413f9f98a4c",
                                    "name": "Johann Sebastian Bach" }]);
    let partita = "Partita no. 2 in D minor, BWV 1004";
    for (folder, id, part_id, arrangement_of) in [
        ("Violin", PARTITA, CHACONNE, serde_json::Value::Null),
        (
            "Lute",
            CATCH_ALL,
            CHACONNE_ARRANGED,
            serde_json::json!({ "id": PARTITA, "title": partita }),
        ),
    ] {
        let hierarchy = serde_json::json!({ "version": 1, "segments": [{ "work_index": 0,
            "path": [
                { "id": id, "title": partita, "name": partita, "composers": bach,
                  "disambiguation": "catch-all for arrangements",
                  "arrangement_of": arrangement_of },
                { "id": part_id, "title": format!("{partita}: V. Chaconne"),
                  "name": "Chaconne", "number": 5, "position": 5 },
            ] }] });
        tagged_wav_with(
            &music.join(folder).join("05.wav"),
            &[
                ("TIT2", "Partita no. 2: V. Chaconne"),
                ("TALB", folder),
                ("TPE1", folder),
                ("TCOM", "Johann Sebastian Bach"),
                ("TRCK", "5"),
            ],
            &[("WORK_HIERARCHY", &hierarchy.to_string())],
        );
    }
    let mut conn = crate::library::tests::test_db();
    let (sender, _receiver) = async_channel::unbounded();
    crate::library::tests::scan_roots(
        &mut conn,
        &crate::library::tests::roots_of(&[&music]),
        &sender,
    )
    .unwrap();
    std::fs::remove_dir_all(&music).unwrap();

    let works = query_works(&conn, &TrackFilter::default(), &[]).unwrap();
    assert_eq!(works.len(), 1, "one work, with the arrangement under it");
    for by in ["work", "track", "album"] {
        assert_eq!(
            gives(&mut conn, &format!("chaconne per:work by:{by}")).len(),
            1,
            "by:{by}"
        );
    }
}

#[test]
fn a_unit_whose_length_is_not_known_counts_as_the_others() {
    // A track whose length isn't known as long as its unit's others on
    // average, and a unit with none known as long as the median unit
    let unknown = |row: Row| row.with(|row| row.length = None);
    let rows = [
        Row::new("A", 1).with(|row| row.length = Some(100)),
        unknown(Row::new("A", 2)),
        Row::new("A", 3).with(|row| row.length = Some(200)),
        unknown(Row::new("B", 1)),
        Row::new("C", 1).with(|row| row.length = Some(1000)),
    ];
    let mut conn = library(&rows);
    assert_eq!(run(&mut conn, "by:whole-album").length, 450 + 1000 + 1000);
    assert_eq!(
        gives(&mut conn, "pick:length by:whole-album"),
        ["A1", "A2", "A3", "B1", "C1"]
    );
    // With no length known, every unit counts as nothing
    let mut conn = library(&[unknown(Row::new("A", 1)), unknown(Row::new("B", 1))]);
    let found = run(&mut conn, "limit:1min by:track");
    assert_eq!(names(&found), ["A1", "B1"]);
    assert_eq!(found.length, 0);
}

#[test]
fn sorting_goes_by_each_key_in_turn_with_missing_values_last() {
    let rate = |album, rate: Option<u32>, added| {
        Row::new(album, 1).with(|row| {
            row.added = added;
            if let Some(rate) = rate {
                row.fields = format!("sr\t{rate}\n");
            }
        })
    };
    let rows = [
        rate("A", Some(48000), 3),
        rate("B", Some(44100), 1),
        rate("C", Some(44100), 2),
        rate("D", None, 4),
        rate("E", None, 5),
    ];
    let mut conn = library(&rows);
    assert_eq!(
        gives(&mut conn, "sort:samplerate,-added by:track"),
        ["C1", "B1", "A1", "E1", "D1"]
    );
    assert_eq!(
        gives(&mut conn, "sort:-samplerate,added by:track"),
        ["A1", "B1", "C1", "D1", "E1"]
    );
    // A date by its start, March 1726 after 1726, those without one last
    // either way
    let composed = |album, date: Option<&str>, added| {
        Row::new(album, 1).with(|row| {
            row.added = added;
            if let Some(date) = date {
                row.fields = format!("cp\t{date}\n");
            }
        })
    };
    let mut dated = library(&[
        composed("A", Some("1791"), 3),
        composed("B", Some("1726/1731"), 1),
        composed("C", Some("1726-03"), 2),
        composed("D", None, 4),
    ]);
    assert_eq!(
        gives(&mut dated, "sort:composed,added by:track"),
        ["B1", "C1", "A1", "D1"]
    );
    assert_eq!(
        gives(&mut dated, "sort:-composed by:track"),
        ["A1", "C1", "B1", "D1"]
    );

    // The play stats: never heard has no last time heard either way, but
    // has 0 plays
    heard(&[(&rows[0], 3, NOW - DAY), (&rows[1], 5, NOW - 9 * DAY)]);
    assert_eq!(
        gives(&mut conn, "sort:played by:track"),
        ["B1", "A1", "C1", "D1", "E1"]
    );
    assert_eq!(
        gives(&mut conn, "sort:-played by:track"),
        ["A1", "B1", "C1", "D1", "E1"]
    );
    assert_eq!(
        gives(&mut conn, "sort:plays by:track"),
        ["C1", "D1", "E1", "A1", "B1"]
    );
}

#[test]
fn the_other_way_round_an_albums_tracks_stay_in_order() {
    let untagged = |album, track| Row::new(album, track).with(|row| row.tagged = false);
    let rows = [
        Row::new("A", 1),
        Row::new("A", 2),
        Row::new("B", 1),
        Row::new("B", 2),
        untagged("C", 1),
    ];
    let mut conn = library(&rows);
    assert_eq!(
        gives(&mut conn, "sort:album by:track"),
        ["A1", "A2", "B1", "B2", "C1"]
    );
    // A track without an album goes last either way
    assert_eq!(
        gives(&mut conn, "sort:-album by:track"),
        ["B1", "B2", "A1", "A2", "C1"]
    );
    assert_eq!(
        gives(&mut conn, "sort:-album by:album"),
        gives(&mut conn, "sort:-album by:track")
    );
}

#[test]
fn an_artist_goes_on_to_the_recording_date_only_as_the_last_key() {
    let by = |album, artist: &str, recorded| {
        Row::new(album, 1).with(|row| {
            row.artist = Some(artist.to_string());
            row.recorded = recorded;
        })
    };
    let rows = [
        by("A", "X", "1990"),
        by("B", "X", "1970"),
        by("C", "Y", "1980"),
    ];
    let mut conn = library(&rows);
    // An artist's albums in the order they were recorded
    assert_eq!(gives(&mut conn, "sort:artist by:album"), ["B1", "A1", "C1"]);
    // And so the other way round too
    assert_eq!(
        gives(&mut conn, "sort:-artist by:album"),
        ["C1", "B1", "A1"]
    );
    // With a key after the artist, that key orders an artist's albums
    assert_eq!(
        gives(&mut conn, "sort:artist,title by:album"),
        ["A1", "B1", "C1"]
    );
    assert_eq!(
        gives(&mut conn, "sort:artist,-recorded by:album"),
        ["A1", "B1", "C1"]
    );
    // The dates of an album go by all its tracks, not only those matched
    let mut conn = library(&[
        Row::new("A", 1)
            .with(|row| row.recorded = "1990")
            .found_by("match"),
        Row::new("B", 1).with(|row| row.recorded = "1980"),
        Row::new("B", 2)
            .with(|row| row.recorded = "2000")
            .found_by("match"),
    ]);
    assert_eq!(
        gives(&mut conn, "match sort:recorded by:track"),
        ["B2", "A1"]
    );
}

#[test]
fn pick_and_sort_go_by_each_other() {
    let rows: Vec<Row> = ["A", "B", "C", "D"]
        .into_iter()
        .map(|album| Row::new(album, 1))
        .collect();
    heard(&[
        (&rows[0], 1, NOW),
        (&rows[1], 9, NOW),
        (&rows[2], 5, NOW),
        (&rows[3], 7, NOW),
    ]);
    let mut conn = library(&rows);
    // The most played first
    assert_eq!(
        gives(&mut conn, "pick:-plays limit:3 by:track"),
        ["B1", "D1", "C1"]
    );
    // Picked by the plays, in the order of the albums
    assert_eq!(
        gives(&mut conn, "pick:-plays limit:3 sort:album by:track"),
        ["B1", "C1", "D1"]
    );
    assert_eq!(
        gives(&mut conn, "pick:-plays limit:3 sort:plays by:track"),
        ["C1", "D1", "B1"]
    );
    // Sorted, and picked in that order
    assert_eq!(
        gives(&mut conn, "sort:plays limit:2 by:track"),
        ["A1", "C1"]
    );
    // With neither, in the order of the albums
    assert_eq!(gives(&mut conn, "limit:3 by:track"), ["A1", "B1", "C1"]);
}

#[test]
fn a_random_order_is_drawn_once_and_keeps_units_whole() {
    let rows: Vec<Row> = ["A", "B", "C", "D", "E", "F"]
        .into_iter()
        .flat_map(|album| [Row::new(album, 1), Row::new(album, 2)])
        .collect();
    let mut conn = library(&rows);
    let mut orders = HashSet::new();
    for seed in 0..8 {
        // The same seed, the same order
        let found = names(&run_seeded(&mut conn, "pick:random limit:3 by:album", seed));
        assert_eq!(
            found,
            names(&run_seeded(&mut conn, "pick:random limit:3 by:album", seed))
        );
        // Three albums whole, each in its order
        assert_eq!(found.len(), 6, "{found:?}");
        for pair in found.chunks(2) {
            assert_eq!(pair[0][..1], pair[1][..1], "{found:?}");
            assert_eq!((&pair[0][1..], &pair[1][1..]), ("1", "2"), "{found:?}");
        }
        orders.insert(found);
        let shuffled = names(&run_seeded(&mut conn, "sort:shuffle by:whole-album", seed));
        assert_eq!(shuffled.len(), 12);
        for pair in shuffled.chunks(2) {
            assert_eq!(pair[0][..1], pair[1][..1], "{shuffled:?}");
        }
        orders.insert(shuffled);
    }
    assert!(orders.len() > 8, "{orders:?}");

    // Only the units that tie by the keys before go in a random order
    let plays = |i: usize, plays| (&rows[2 * i], plays, NOW - 100 * DAY);
    heard(&[plays(0, 2), plays(1, 1), plays(2, 2), plays(3, 1)]);
    for seed in 0..8 {
        let found = names(&run_seeded(
            &mut conn,
            "sort:-plays,random by:whole-album",
            seed,
        ));
        let albums: String = found.iter().step_by(2).map(|name| &name[..1]).collect();
        let (most, rest) = albums.split_at(2);
        let (fewer, never) = rest.split_at(2);
        assert!(["AC", "CA"].contains(&most), "{albums}");
        assert!(["BD", "DB"].contains(&fewer), "{albums}");
        assert!(["EF", "FE"].contains(&never), "{albums}");
    }
}

#[test]
fn the_shuffle_keeps_an_artist_from_coming_twice_in_a_row() {
    let by = |album, artist: &str| {
        Row::new(album, 1).with(|row| {
            row.artist = Some(artist.to_string());
        })
    };
    let rows = [by("A", "X"), by("B", "X"), by("C", "Y"), by("D", "Y")];
    let mut conn = library(&rows);
    for seed in 0..8 {
        let found = names(&run_seeded(&mut conn, "sort:shuffle by:track", seed));
        let artists: Vec<bool> = found
            .iter()
            .map(|name| ["A1", "B1"].contains(&name.as_str()))
            .collect();
        assert!(
            artists.windows(2).all(|pair| pair[0] != pair[1]),
            "{found:?}"
        );
    }
}

// So that a smart playlist shuffles as the queue's Shuffle does: a
// movement goes by the composers its work is listed under, which the
// library keeps with their sort names, rather than by its Composer tag
#[test]
fn the_shuffle_keeps_apart_the_artists_the_queues_shuffle_does() {
    use std::collections::BTreeMap;

    use crate::{
        audio::Track,
        library::tests::{roots_of, scan_roots, sort_test_files},
    };

    let (music, files) = sort_test_files("rule-shuffle-artists");
    let mut conn = crate::library::tests::test_db();
    let (sender, _receiver) = async_channel::unbounded();
    scan_roots(&mut conn, &roots_of(&[&music]), &sender).unwrap();
    let paths: Vec<PathBuf> = conn
        .prepare("SELECT path FROM tracks")
        .unwrap()
        .query_map([], |row| Ok(path_from_bytes(row.get(0)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    let paths: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
    let library: BTreeMap<PathBuf, Option<String>> = read_firsts(&conn, &paths, true)
        .unwrap()
        .into_iter()
        .map(|first| (first.entry.path.clone(), first.shuffle_artist()))
        .collect();

    let receiver =
        crate::audio::load_tracks(files.iter().map(gio::File::for_path).collect(), false);
    let queue: BTreeMap<PathBuf, Option<String>> =
        std::iter::from_fn(|| receiver.recv_blocking().ok())
            .flatten()
            .map(Track::new)
            .map(|track| (track.sort_entry().path, track.shuffle_artist()))
            .collect();

    assert_eq!(queue, library);
    let lacrimosa = &library[&music.join("Requiem/08 Lacrimosa.wav")];
    assert_eq!(lacrimosa.as_deref(), Some("Wolfgang Amadeus Mozart"));

    std::fs::remove_dir_all(&music).unwrap();
}

#[test]
fn a_rule_gives_the_last_arrival_number_with_its_tracks() {
    let mut conn = library(&[Row::new("A", 1)]);
    conn.execute("UPDATE library_state SET last_arrival = 7", [])
        .unwrap();
    let library_id: String = conn
        .query_row("SELECT library_id FROM library_state", [], |row| row.get(0))
        .unwrap();
    assert_eq!(library_id.len(), 32);
    let found = run(&mut conn, "all");
    assert_eq!((&*found.library_id, found.last_arrival), (&*library_id, 7));
    // A rule with an error finds nothing, but still says them
    let query = Query::parse("year:abc", Mode::Rule);
    assert!(query.has_errors());
    let mut rng = StdRng::seed_from_u64(0);
    let found =
        query_rule_tracks(&mut conn, &query, None, &[], Context { now: NOW }, &mut rng).unwrap();
    assert_eq!(
        found,
        RuleTracks {
            library_id,
            last_arrival: 7,
            ..Default::default()
        }
    );
}

// In the middle of a scan, a rule gives the number from before it, so that
// a queue that follows it takes in all the files the scan numbers, an album
// whose tracks are written in two chunks as a whole; the files come in
// once it's over
#[test]
fn in_the_middle_of_a_scan_a_rule_gives_the_number_from_before_it() {
    let mut conn = library(&[Row::new("A", 1)]);
    conn.execute("UPDATE library_state SET last_arrival = 7", [])
        .unwrap();
    let numbering = seen::Numbering::start(&conn).unwrap();
    // A chunk of the scan numbers two files
    conn.execute("UPDATE library_state SET last_arrival = 9", [])
        .unwrap();
    assert_eq!(run(&mut conn, "all").last_arrival, 7);
    drop(numbering);
    assert_eq!(run(&mut conn, "all").last_arrival, 9);
}

// Nor do the files a scan is numbering come in before it's over: taken in
// then, they'd be past the number the queue is left with, and would come
// in again at its end, and half of an album would come in without the rest
#[test]
fn the_files_a_scan_is_numbering_arrive_once_it_is_over() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("B", 1).found_by("bach"),
        Row::new("B", 2).found_by("bach"),
    ];
    let mut conn = library(&rows);
    // A1 came in before the scan, which has numbered B1, in its first
    // chunk, and not yet B2
    arrived(&conn, &[(&rows[0].path, 1)]);
    let id = library_id(&conn);
    let numbering = seen::Numbering::start(&conn).unwrap();
    arrived(&conn, &[(&rows[1].path, 2)]);

    let got = arrivals(&mut conn, "bach by:track", &id, 0);
    assert_eq!(arrival_names(&got), ["A1"]);
    assert_eq!(got.last_arrival, 1);
    // Nothing for a queue that has the number from before the scan, nor
    // among those that wait to be added
    let got = arrivals(&mut conn, "bach by:track", &id, 1);
    assert!(got.paths.is_empty());
    assert_eq!(got.last_arrival, 1);
    let got = arrivals_up_to(&mut conn, "bach by:track", &id, 0, Some(2));
    assert_eq!(arrival_names(&got), ["A1"]);

    // Its last chunk numbers B2, and it's over
    arrived(&conn, &[(&rows[2].path, 3)]);
    drop(numbering);
    let got = arrivals(&mut conn, "bach by:track", &id, 1);
    assert_eq!(arrival_names(&got), ["B1", "B2"]);
    assert_eq!(got.last_arrival, 3);
}

// The tracks and the last arrival number come from one moment of the
// library, though the scan commits more on its own connection in between,
// as SQLite's log (WAL) lets a read go on with what it saw first
#[test]
fn a_rule_reads_one_moment_of_the_library() {
    let dir = crate::library::tests::test_dir("rule-moment");
    let path = dir.join("library.db");
    let mut reader = open_at(&path).unwrap();
    let writer = open_at(&path).unwrap();
    insert(&writer, &[Row::new("A", 1)]);
    let rule = Query::parse("all by:track", Mode::Rule);
    let read = |conn: &rusqlite::Connection| {
        let run = RuleRun {
            query: &rule,
            sources: None,
            hidden: &[],
            among: Among::All,
            context: Context { now: NOW },
        };
        // No scan numbers files, so the number is the library's
        let settled = seen::settled_arrival(conn).unwrap();
        let units = read_rule(conn, run, &settled).unwrap();
        (units.found.len(), units.last_arrival)
    };

    let tx = reader.transaction().unwrap();
    // The moment is the one of the transaction's first read
    let _: i64 = tx
        .query_row("SELECT COUNT(*) FROM tracks", [], |row| row.get(0))
        .unwrap();
    insert(&writer, &[Row::new("B", 1)]);
    writer
        .execute(
            "UPDATE library_state SET last_arrival = last_arrival + 1",
            [],
        )
        .unwrap();
    assert_eq!(read(&tx), (1, 0));
    tx.commit().unwrap();
    assert_eq!(read(&reader), (2, 1));

    drop((reader, writer));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn the_tracks_in_the_hidden_folders_are_left_out() {
    let mut conn = library(&[Row::new("A", 1), Row::new("B", 1), Row::new("B", 2)]);
    let query = Query::parse("by:whole-album", Mode::Rule);
    let mut rng = StdRng::seed_from_u64(0);
    let hidden = [PathBuf::from("/music/B")];
    let found = query_rule_tracks(
        &mut conn,
        &query,
        None,
        &hidden,
        Context { now: NOW },
        &mut rng,
    )
    .unwrap();
    assert_eq!(names(&found), ["A1"]);
}

#[test]
fn the_relative_dates_and_the_play_stats_go_by_the_rules_time() {
    let rows = [Row::new("A", 1), Row::new("B", 1), Row::new("C", 1)];
    // Heard 60 and 62 days before the rule's time, and never
    heard(&[(&rows[0], 4, NOW - 60 * DAY), (&rows[1], 3, NOW - 62 * DAY)]);
    let mut conn = library(&rows);
    assert_eq!(gives(&mut conn, "plays:3.. played:<-61d by:track"), ["B1"]);
    assert_eq!(
        gives(&mut conn, "has:played sort:-played by:track"),
        ["A1", "B1"]
    );
}

// Units that tie by the keys of `pick:` at the limit go in the order of
// their albums, whose first tracks are read for it: the tracks are in the
// library in another order
#[test]
fn units_that_tie_at_the_limit_go_by_the_order_of_their_albums() {
    let rows = [
        Row::new("C", 1),
        Row::new("A", 1),
        Row::new("B", 1),
        Row::new("D", 1),
    ];
    heard(&[
        (&rows[0], 2, NOW - DAY),
        (&rows[1], 2, NOW - DAY),
        (&rows[2], 2, NOW - DAY),
        (&rows[3], 5, NOW - DAY),
    ]);
    let mut conn = library(&rows);
    assert_eq!(
        gives(&mut conn, "pick:-plays limit:2 by:track"),
        ["D1", "A1"]
    );
}

// A limit of a length passes over the units that don't fit, and goes on
// with those that do, after units that tie and fit only in part
#[test]
fn a_limit_of_a_length_goes_on_past_units_that_do_not_fit() {
    let rows = [
        Row::new("A", 1).with(|row| row.length = Some(300)),
        Row::new("C", 1),
        Row::new("B", 1),
        Row::new("D", 1).with(|row| row.length = Some(50)),
        Row::new("E", 1).with(|row| row.length = Some(90)),
    ];
    heard(&[
        (&rows[0], 5, NOW - DAY),
        (&rows[1], 4, NOW - DAY),
        (&rows[2], 4, NOW - DAY),
        (&rows[3], 1, NOW - DAY),
        (&rows[4], 0, NOW - DAY),
    ]);
    let mut conn = library(&rows);
    // A doesn't fit in 3 minutes; of B and C, which tie, B fits first and
    // leaves 80 seconds, which D fits in, and E doesn't
    assert_eq!(
        gives(&mut conn, "pick:-plays limit:3min by:track"),
        ["B1", "D1"]
    );
}

// When no unit fits in a limit of a length, the first of those that tie
// first comes alone, in the order of their albums
#[test]
fn when_no_unit_fits_the_first_of_those_that_tie_comes_alone() {
    let rows = [
        Row::new("B", 1).with(|row| row.length = Some(300)),
        Row::new("A", 1).with(|row| row.length = Some(300)),
    ];
    heard(&[(&rows[0], 2, NOW - DAY), (&rows[1], 2, NOW - DAY)]);
    let mut conn = library(&rows);
    assert_eq!(gives(&mut conn, "pick:-plays limit:1min by:track"), ["A1"]);
}

// Reading the first tracks of only the units that a limit can keep gives
// what reading those of all the units gives, on a library where many
// units tie by the keys, under each unit, limit and random order
#[test]
fn reading_the_units_a_limit_can_keep_gives_what_reading_all_gives() {
    let mut rows = Vec::new();
    for (album, tracks) in [("E", 3), ("B", 4), ("D", 2), ("A", 3), ("C", 4)] {
        for track in 1..=tracks {
            let row = Row::new(album, track).with(|row| {
                row.added = i64::from(track % 2);
                row.length = match (album, track) {
                    ("A", 2) | ("D", _) => None,
                    ("B", 1) => Some(900),
                    (_, track) => Some(u64::from(track) * 70),
                };
            });
            rows.push(if album == "B" || album == "C" {
                row.movement(if album == "B" { "sonata" } else { "suite" }, "1", "X")
            } else {
                row
            });
        }
    }
    // Plays and last listens that many tracks share; some never heard
    let stats: Vec<(&Row, u32, i64)> = rows
        .iter()
        .zip(0i64..)
        .filter(|(_, i)| i % 4 != 3)
        .map(|(row, i)| (row, (i % 3) as u32 + 1, NOW - (i % 2 + 1) * 70 * DAY))
        .collect();
    heard(&stats);
    let mut conn = library(&rows);
    let mut rules: Vec<String> = [
        "pick:-plays limit:3",
        "pick:-plays@-26w limit:3",
        "pick:-plays per:album=1 limit:3",
        "pick:random per:album limit:2",
        "pick:-plays@-26w,-played limit:2 sort:-plays,album",
        "plays@-1y:2.. pick:-plays@-1y,random limit:4",
        "pick:-plays limit:1 sort:title",
        "pick:-plays,played limit:4",
        "pick:plays,-added limit:5 sort:-plays",
        "pick:-played limit:2",
        "pick:added limit:2",
        "pick:-length limit:3",
        "pick:-favorited limit:2",
        "sort:-plays limit:3",
        "limit:3",
        "pick:-plays limit:7min",
        "pick:added limit:10min",
        "pick:-length limit:4min",
        "pick:-plays limit:1min",
        "has:played pick:-plays limit:3min sort:album",
        "pick:-plays,random limit:3",
        "pick:random limit:5min",
        "pick:random limit:2 sort:title",
        "pick:-plays,random limit:6min sort:shuffle",
    ]
    .iter()
    .flat_map(|rule| ["track", "album", "whole-album", "work"].map(|by| format!("{rule} by:{by}")))
    .collect();
    rules.extend(
        crate::window::SmartPlaylist::ALL
            .iter()
            .map(|kind| kind.rule().to_string()),
    );
    for rule in &rules {
        let query = Query::parse(rule, Mode::Rule);
        assert!(!query.has_errors(), "{rule}: {:?}", query.problems());
        for seed in 0..10 {
            let context = Context { now: NOW };
            let mut rng = StdRng::seed_from_u64(seed);
            let few = query_rule_tracks(&mut conn, &query, None, &[], context, &mut rng);
            let mut rng = StdRng::seed_from_u64(seed);
            let all = query_rule_tracks_among_all(&mut conn, &query, context, &mut rng);
            assert_eq!(few.unwrap(), all.unwrap(), "{rule}, seed {seed}");
        }
    }
}

// More units than `read_firsts()` reads in one query, each sorted and
// named by its own first track
#[test]
fn every_unit_goes_by_its_own_first_track() {
    let count = 2 * u32::try_from(FIRSTS_PER_QUERY).unwrap() + 1;
    let rows: Vec<Row> = (0..count)
        .map(|i| Row::new(&format!("A{i:04}"), 1))
        .collect();
    let mut conn = library(&rows);
    let found = run(&mut conn, "sort:-title by:track");
    let backwards: Vec<String> = rows
        .iter()
        .rev()
        .map(|row| format!("{}1", row.album))
        .collect();
    assert_eq!(names(&found), backwards);
    assert_eq!(found.names, ["A1000 1", "A0999 1", "A0998 1"]);
}

// A rule stopped while its tracks are read stops with an error, and the
// connection, which a thread keeps for its later queries, reads as before
// afterwards, even after a query that panicked, see `stoppable()`
#[test]
fn a_stopped_rule_stops_and_its_connection_reads_on() {
    // Enough tracks for SQLite to look at whether it was stopped
    let rows: Vec<Row> = (0..300).map(|i| Row::new(&format!("A{i:03}"), 1)).collect();
    let mut conn = library(&rows);
    let stop = Arc::new(AtomicBool::new(true));
    let query = Query::parse("by:track", Mode::Rule);
    let stopped = stoppable(&mut conn, &stop, |conn| {
        let mut rng = StdRng::seed_from_u64(0);
        query_rule_tracks(conn, &query, None, &[], Context { now: NOW }, &mut rng)
    });
    assert_eq!(
        stopped.unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::OperationInterrupted)
    );
    // The stop is still set, so a check left on the connection would stop
    // these too
    assert_eq!(run(&mut conn, "by:track").units, rows.len());
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        stoppable(&mut conn, &stop, |_| -> rusqlite::Result<()> {
            panic!("a query that panics")
        })
    }));
    assert!(panicked.is_err());
    assert_eq!(run(&mut conn, "by:track").units, rows.len());
}

// Times carrying out rules over a library of 50,000 tracks on 5,000
// albums, each by an artist of its own, half of them movements of works
// in five tracks, as a rule
// without a limit reads every track, and the new arrivals carry out the
// rule over the whole library after each scan. Then the built-in smart
// playlists' rules, with 10,000 of the tracks heard, as after years of
// listening, as theirs match every track that was heard:
//   cargo test --release time_rules -- --ignored --nocapture
#[test]
#[ignore]
fn time_rules() {
    let composers = ["bach", "handel", "vivaldi"];
    let rows: Vec<Row> = (0..50_000u32)
        .map(|i| {
            let album = format!("Album {}", i / 10);
            let row = Row::new(&album, i % 10 + 1).with(|row| {
                row.added = i64::from(i);
                row.length = Some(u64::from(100 + i % 300));
                row.recorded = ["1965", "1980-03", "2001-11-02"][(i % 3) as usize];
                // An artist for each album, as the shuffle works its
                // spread out by the artists
                row.artist = Some(format!("artist {}", i / 10));
            });
            if i % 10 < 5 {
                let work = ["partita", "suite", "sonata"][(i / 10 % 3) as usize];
                let place = ["1", "2", "3", "4", "5"][(i % 10) as usize];
                row.movement(work, place, "X")
            } else {
                row
            }
            .found_by(composers[(i / 10 % 3) as usize])
        })
        .collect();
    let mut conn = crate::library::tests::test_db();
    let tx = conn.unchecked_transaction().unwrap();
    insert(&tx, &rows);
    tx.commit().unwrap();
    for text in [
        "by:track",
        "by:whole-album",
        "by:work",
        "bach sort:recorded by:whole-work",
        "pick:shuffle limit:2h by:whole-work",
        "pick:random limit:2h by:whole-work",
        "pick:shuffle limit:2h by:track",
        "pick:-added limit:50 sort:album by:whole-album",
    ] {
        time_rule(&mut conn, text);
    }
    // Each heard from 1 to 12 times, last over the two years before
    let stats: Vec<(&Row, u32, i64)> = rows
        .iter()
        .step_by(5)
        .zip(0i64..)
        .map(|(row, n)| (row, (n % 12) as u32 + 1, NOW - (n * 7919 % 730) * DAY))
        .collect();
    heard(&stats);
    for kind in crate::window::SmartPlaylist::ALL {
        time_rule(&mut conn, kind.rule());
    }

    // A favorite work, which a rule and each statement of a search widen
    // by reading every track of a work, see `WorkListings`
    crate::library::TEST_SEARCH_STATS.with_borrow_mut(|stats| {
        stats.favorite_works = HashSet::from(["partita".to_string()]);
    });
    let median = |run: &dyn Fn()| {
        let mut times: Vec<std::time::Duration> = (0..5)
            .map(|_| {
                let start = std::time::Instant::now();
                run();
                start.elapsed()
            })
            .collect();
        times.sort();
        times[2].as_secs_f64() * 1000.0
    };
    let listings = median(&|| {
        crate::library::query_work_listings(&conn, &[]).unwrap();
    });
    println!("the works listed under others: {listings:.0} ms");
    time_rule(&mut conn, "is:favorite-work by:whole-work");
    let filter = TrackFilter {
        query: TrackFilter::query("is:favorite-work"),
        ..TrackFilter::default()
    };
    let albums = median(&|| {
        assert!(
            !crate::library::query_search_albums(&conn, &filter, &[])
                .unwrap()
                .is_empty()
        );
    });
    println!("the album search for is:favorite-work: {albums:.0} ms");
}

// Prints the median time of five runs of a rule, see `time_rules()`
fn time_rule(conn: &mut rusqlite::Connection, text: &str) {
    let mut times: Vec<std::time::Duration> = (0..5)
        .map(|seed| {
            let start = std::time::Instant::now();
            let found = run_seeded(conn, text, seed);
            assert!(!found.paths.is_empty());
            start.elapsed()
        })
        .collect();
    times.sort();
    println!("{text}: {:.0} ms", times[2].as_secs_f64() * 1000.0);
}

// Save Search as Smart Playlist…: the rule made from what an album page
// searches for and picks, `library_view::search_rule()`, gives the tracks
// that the page plays

// A WAV file tagged with ID3v2 text frames, in a folder made for it
fn tagged_wav(path: &std::path::Path, frames: &[(&'static str, &str)]) {
    tagged_wav_with(path, frames, &[]);
}

// The files of `sort_test_files()`, scanned, with an album whose two tracks
// spell their composer two ways, which the list of composers has as one
fn scanned_music(name: &str) -> (PathBuf, rusqlite::Connection) {
    use crate::library::tests::{roots_of, scan_roots, sort_test_files};

    let (music, _) = sort_test_files(name);
    let album = music.join("Humoresques");
    for (track, composer) in [("1", "Antonín Dvořák"), ("2", "ANTONIN DVORAK")] {
        let title = format!("Humoresque no. {track}");
        tagged_wav(
            &album.join(format!("0{track}.wav")),
            &[
                ("TIT2", &title),
                ("TALB", "Humoresques"),
                ("TCOM", composer),
                ("TPE1", "Josef Suk"),
                ("TRCK", track),
            ],
        );
    }
    let mut conn = crate::library::tests::test_db();
    let (sender, _receiver) = async_channel::unbounded();
    scan_roots(&mut conn, &roots_of(&[&music]), &sender).unwrap();
    (music, conn)
}

// The tracks the rule of a search gives, whatever their order
fn saved_search_tracks(conn: &mut rusqlite::Connection, rule: &str) -> BTreeSet<PathBuf> {
    let query = Query::parse(rule, Mode::Rule);
    assert!(
        query.problems().is_empty(),
        "{rule}: {:?}",
        query.problems()
    );
    query_rule_tracks(
        conn,
        &query,
        None,
        &[],
        Context { now: NOW },
        &mut StdRng::seed_from_u64(0),
    )
    .unwrap()
    .paths
    .into_iter()
    .collect()
}

// The tracks a page plays for what it searches for and picks, as the
// window takes them: the whole albums it finds, the tracks it matches with
// the Tracks toggle, or all the tracks of the recordings of the works it
// lists, of only the favorite works while the heart is on, which the Works
// page keeps from the works found rather than filtering the tracks
fn page_tracks(
    conn: &rusqlite::Connection,
    items: LibraryItems,
    filter: &TrackFilter,
    favorite_works: Option<&HashSet<String>>,
) -> BTreeSet<PathBuf> {
    use crate::library::{
        query_album_tracks, query_search_albums, query_work_recordings, query_works,
    };

    match items {
        LibraryItems::Albums => query_search_albums(conn, filter, &[])
            .unwrap()
            .into_keys()
            .flat_map(|album| {
                query_album_tracks(conn, &album, &TrackFilter::default(), &[]).unwrap()
            })
            .map(|(_, path)| path)
            .collect(),
        LibraryItems::Tracks => matching_tracks(conn, filter),
        LibraryItems::Works => query_works(conn, filter, &[])
            .unwrap()
            .into_iter()
            .filter(|work| favorite_works.is_none_or(|favorites| work.is_among(favorites)))
            .flat_map(|work| query_work_recordings(conn, &work.keys(), filter, &[]).unwrap())
            .flat_map(|recording| recording.paths)
            .collect(),
    }
}

// The tracks the filter matches, as the Tracks toggle takes them from the
// albums the search finds
fn matching_tracks(conn: &rusqlite::Connection, filter: &TrackFilter) -> BTreeSet<PathBuf> {
    use crate::library::{query_album_tracks, query_search_albums};

    query_search_albums(conn, filter, &[])
        .unwrap()
        .into_keys()
        .flat_map(|album| query_album_tracks(conn, &album, filter, &[]).unwrap())
        .map(|(_, path)| path)
        .collect()
}

// So that `composer:=` and `performer:=` on a name never find less than
// picking the composer or the performer, which goes by a key
#[test]
fn a_pick_as_a_term_finds_the_tracks_the_pick_finds() {
    use crate::library::{Counted, query_composers, query_performers};

    let (music, mut conn) = scanned_music("saved-picks");
    let all = TrackFilter::default();
    let composers = query_composers(&conn, &[], &all, Counted::Albums).unwrap();
    let performers = query_performers(&conn, &[], &all, Counted::Albums).unwrap();
    let mut picks: Vec<(TrackFilter, String)> = Vec::new();
    for composer in &composers {
        let rule = search_rule("", Some(&composer.name), None, false, LibraryItems::Tracks);
        let filter = TrackFilter {
            composer: Some(composer.key.clone()),
            ..TrackFilter::default()
        };
        picks.push((filter, rule.unwrap()));
    }
    for performer in &performers {
        let rule = search_rule("", None, Some(&performer.name), false, LibraryItems::Tracks);
        let filter = TrackFilter {
            performer: Some(performer.key.clone()),
            ..TrackFilter::default()
        };
        picks.push((filter, rule.unwrap()));
    }
    // A composer of a work's movement whose name folds "ß", who finished
    // it, and one spelled two ways; a conductor who plays the violin, a
    // pianist who is only in a CUE sheet, and a band
    for key in ["franz xaver sussmayr", "antonin dvorak", "ray davies"] {
        assert!(composers.iter().any(|c| c.key == key), "{key}");
    }
    for key in ["reinhard goebel", "rosalyn tureck", "the kinks"] {
        assert!(performers.iter().any(|p| p.key == key), "{key}");
    }
    for (filter, rule) in picks {
        let picked = matching_tracks(&conn, &filter);
        assert!(!picked.is_empty(), "{rule}");
        assert_eq!(saved_search_tracks(&mut conn, &rule), picked, "{rule}");
    }
    let dvorak = composers
        .iter()
        .find(|composer| composer.key == "antonin dvorak")
        .unwrap();
    let rule = search_rule("", Some(&dvorak.name), None, false, LibraryItems::Tracks).unwrap();
    assert_eq!(saved_search_tracks(&mut conn, &rule).len(), 2, "{rule}");

    std::fs::remove_dir_all(&music).unwrap();
}

// The search `a OR b` stays whole in the rule, with the composer picked
// beside it, on each page
#[test]
fn a_search_with_or_and_a_pick_finds_what_the_page_finds() {
    use crate::library::{Counted, query_composers};

    let (music, mut conn) = scanned_music("saved-or");
    let composers = query_composers(&conn, &[], &TrackFilter::default(), Counted::Albums).unwrap();
    let mozart = composers
        .iter()
        .find(|composer| composer.key == "wolfgang amadeus mozart")
        .unwrap();
    let search = "allegro OR lacrimosa";
    let filter = TrackFilter {
        query: TrackFilter::query(search),
        composer: Some(mozart.key.clone()),
        ..TrackFilter::default()
    };
    let lacrimosa = music.join("Requiem/08 Lacrimosa.wav");
    for items in [
        LibraryItems::Albums,
        LibraryItems::Tracks,
        LibraryItems::Works,
    ] {
        let rule = search_rule(search, Some(&mozart.name), None, false, items).unwrap();
        assert!(
            rule.starts_with("(allegro OR lacrimosa) composer:="),
            "{rule}"
        );
        let page = page_tracks(&conn, items, &filter, None);
        assert_eq!(page, BTreeSet::from([lacrimosa.clone()]), "{items:?}");
        assert_eq!(saved_search_tracks(&mut conn, &rule), page, "{rule}");
    }
    // Joined as texts, they'd find Bach's Allegro too
    let joined = format!("{search} composer:=\"{}\" by:track", mozart.name);
    assert_eq!(saved_search_tracks(&mut conn, &joined).len(), 2, "{joined}");

    std::fs::remove_dir_all(&music).unwrap();
}

// The heart shows the favorite albums, tracks or works of the page, which
// the rule finds with `is:`
#[test]
fn the_heart_finds_the_favorites_of_each_page() {
    use crate::library::Favorites;

    let (music, mut conn) = scanned_music("saved-heart");
    let favorite_track = music.join("Humoresques/01.wav");
    let favorite_album: String = conn
        .query_row(
            "SELECT album_id FROM tracks WHERE path = ?1",
            [music
                .join("Village Green/01 Village Green.wav")
                .as_os_str()
                .as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    let favorite_work: String = conn
        .query_row(
            "SELECT work_key FROM tracks WHERE path = ?1",
            [music
                .join("Brandenburg Concertos/01 Allegro.wav")
                .as_os_str()
                .as_bytes()],
            |row| row.get(0),
        )
        .unwrap();
    let favorite_works = HashSet::from([favorite_work]);
    crate::library::TEST_SEARCH_STATS.set(SearchStats {
        favorites: HashMap::from([(uri(&favorite_track.to_string_lossy()), NOW)]),
        favorite_albums: BTreeSet::from([favorite_album.clone()]),
        favorite_works: favorite_works.clone(),
        ..SearchStats::default()
    });

    for search in ["", "humoresque OR village OR allegro OR lacrimosa"] {
        for items in [
            LibraryItems::Albums,
            LibraryItems::Tracks,
            LibraryItems::Works,
        ] {
            // As `LibraryView::wanted_filter()` has them
            let favorites = match items {
                LibraryItems::Albums => {
                    Some(Favorites::Albums(Arc::from([favorite_album.clone()])))
                }
                LibraryItems::Tracks => {
                    Some(Favorites::Tracks(Arc::from([favorite_track.clone()])))
                }
                LibraryItems::Works => None,
            };
            let filter = TrackFilter {
                query: TrackFilter::query(search),
                favorites,
                ..TrackFilter::default()
            };
            let page = page_tracks(&conn, items, &filter, Some(&favorite_works));
            assert_eq!(page.len(), 1, "{search} on {items:?}: {page:?}");
            let rule = search_rule(search, None, None, true, items).unwrap();
            assert_eq!(saved_search_tracks(&mut conn, &rule), page, "{rule}");
        }
    }
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());

    std::fs::remove_dir_all(&music).unwrap();
}

// `by:whole-work` takes the tracks that aren't part of a work too, each on
// its own, which the Works page doesn't show
#[test]
fn a_search_saved_from_the_works_page_takes_only_works() {
    let (music, mut conn) = scanned_music("saved-works");
    // The Allegro, of a concerto, recorded in 1986, and Village Green, of
    // no work, first released in 1968
    let search = "year:1960..1990";
    let filter = TrackFilter {
        query: TrackFilter::query(search),
        ..TrackFilter::default()
    };
    let page = page_tracks(&conn, LibraryItems::Works, &filter, None);
    assert_eq!(
        page,
        BTreeSet::from([music.join("Brandenburg Concertos/01 Allegro.wav")])
    );
    let rule = search_rule(search, None, None, false, LibraryItems::Works).unwrap();
    assert_eq!(rule, "year:1960..1990 has:work by:whole-work");
    assert_eq!(saved_search_tracks(&mut conn, &rule), page);
    let without = saved_search_tracks(&mut conn, &format!("{search} by:whole-work"));
    assert!(
        without.contains(&music.join("Village Green/01 Village Green.wav")),
        "{without:?}"
    );

    std::fs::remove_dir_all(&music).unwrap();
}

// A partita, Busoni's arrangement of it, and an arrangement of that for two
// pianos, which the Works page lists under the partita, each on an album
// of its own; and a suite of the same composer, on its own
fn arranged_partita() -> rusqlite::Connection {
    let conn = crate::library::tests::test_db();
    let bach = "\njohann sebastian bach\tJohann Sebastian Bach\tBach, Johann Sebastian\n";
    for (path, key, of_id, label) in [
        ("/m/violin/01", "partita", None, None),
        (
            "/m/piano/01",
            "busoni",
            Some("partita"),
            Some("for piano, Busoni"),
        ),
        (
            "/m/pianos/01",
            "pianos",
            Some("busoni"),
            Some("for two pianos"),
        ),
        ("/m/cello/01", "suite", None, None),
    ] {
        let album = path.split('/').nth(2).unwrap();
        conn.execute(
            "INSERT INTO tracks (path, file, mtime, ctime, size, added, album_id, album, track,
                                 work_key, work, work_composers, fields,
                                 work_arrangement_of, work_arrangement, work_arrangement_of_id)
             VALUES (?1, ?1, 0, 0, 0, 0, ?2, ?2, 1, ?3, ?3, ?4, 'wk\tpartita\n',
                     ?5, ?6, ?7)",
            rusqlite::params![
                path.as_bytes(),
                album,
                key,
                bach,
                of_id.map(|_| "Partita"),
                label,
                of_id,
            ],
        )
        .unwrap();
    }
    conn
}

fn paths(paths: &[&str]) -> BTreeSet<PathBuf> {
    paths.iter().map(PathBuf::from).collect()
}

// The Works page counts a work as a favorite when it, or a work listed
// under it, is one, and shows all their recordings; `is:favorite-work`
// counts the same works, so the rule saved with the heart on finds what the
// page shows, whichever of them is the favorite
#[test]
fn the_heart_of_the_works_page_and_its_saved_search_agree() {
    let mut conn = arranged_partita();
    let group = paths(&["/m/violin/01", "/m/piano/01", "/m/pianos/01"]);
    let rule = search_rule("", None, None, true, LibraryItems::Works).unwrap();
    assert_eq!(rule, "is:favorite-work has:work by:whole-work");
    for favorite in ["partita", "busoni", "pianos"] {
        let favorite_works = HashSet::from([favorite.to_string()]);
        crate::library::TEST_SEARCH_STATS.set(SearchStats {
            favorite_works: favorite_works.clone(),
            ..SearchStats::default()
        });
        let page = page_tracks(
            &conn,
            LibraryItems::Works,
            &TrackFilter::default(),
            Some(&favorite_works),
        );
        assert_eq!(page, group, "{favorite}");
        assert_eq!(saved_search_tracks(&mut conn, &rule), page, "{favorite}");
        for by in ["track", "work"] {
            assert_eq!(
                saved_search_tracks(&mut conn, &format!("is:favorite-work by:{by}")),
                group,
                "{favorite} by:{by}"
            );
        }
        assert_eq!(
            saved_search_tracks(&mut conn, "-is:favorite-work by:track"),
            paths(&["/m/cello/01"]),
            "{favorite}"
        );
    }
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

// The searches of the album pages count the works of the heart as one too,
// so that `is:favorite-work` typed there finds what the rule does, and on
// the Works page lists the work with all its recordings
#[test]
fn the_searches_of_the_pages_find_the_works_of_the_heart() {
    use crate::library::query_works;

    let conn = arranged_partita();
    let filter = TrackFilter {
        query: TrackFilter::query("is:favorite-work"),
        ..TrackFilter::default()
    };
    for favorite in ["partita", "pianos"] {
        crate::library::TEST_SEARCH_STATS.set(SearchStats {
            favorite_works: HashSet::from([favorite.to_string()]),
            ..SearchStats::default()
        });
        let found = matching_tracks(&conn, &filter);
        assert_eq!(
            found,
            paths(&["/m/violin/01", "/m/piano/01", "/m/pianos/01"]),
            "{favorite}"
        );
        let works: Vec<(String, u32)> = query_works(&conn, &filter, &[])
            .unwrap()
            .into_iter()
            .map(|work| (work.key, work.recordings))
            .collect();
        assert_eq!(works, [("partita".to_string(), 3)], "{favorite}");
    }
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

// With the partita's album in a hidden folder, Busoni's arrangement is on
// its own on the Works page, with the one listed under it, and the rule
// goes by the same
#[test]
fn a_hidden_folder_splits_the_works_of_the_heart_as_on_the_page() {
    use crate::library::{query_work_recordings, query_works};

    let mut conn = arranged_partita();
    let hidden = [PathBuf::from("/m/violin")];
    let rule = search_rule("", None, None, true, LibraryItems::Works).unwrap();
    for (favorite, found) in [
        ("partita", paths(&[])),
        ("busoni", paths(&["/m/piano/01", "/m/pianos/01"])),
    ] {
        let favorite_works = HashSet::from([favorite.to_string()]);
        crate::library::TEST_SEARCH_STATS.set(SearchStats {
            favorite_works: favorite_works.clone(),
            ..SearchStats::default()
        });
        let all = TrackFilter::default();
        let page: BTreeSet<PathBuf> = query_works(&conn, &all, &hidden)
            .unwrap()
            .into_iter()
            .filter(|work| work.is_among(&favorite_works))
            .flat_map(|work| query_work_recordings(&conn, &work.keys(), &all, &hidden).unwrap())
            .flat_map(|recording| recording.paths)
            .collect();
        assert_eq!(page, found, "{favorite}");
        let query = Query::parse(&rule, Mode::Rule);
        let tracks = query_rule_tracks(
            &mut conn,
            &query,
            None,
            &hidden,
            Context { now: NOW },
            &mut StdRng::seed_from_u64(0),
        )
        .unwrap();
        assert_eq!(
            tracks.paths.into_iter().collect::<BTreeSet<_>>(),
            found,
            "{favorite}"
        );
    }
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

// The files at `paths` came into the library with the arrival numbers
// given, the last of them the library's last number
fn arrived(conn: &rusqlite::Connection, files: &[(&str, i64)]) {
    for (path, number) in files {
        conn.execute(
            "INSERT INTO seen_files (path, arrival) VALUES (?1, ?2)",
            rusqlite::params![path.as_bytes(), number],
        )
        .unwrap();
    }
    let last = files.iter().map(|(_, number)| *number).max().unwrap_or(0);
    conn.execute("UPDATE library_state SET last_arrival = ?1", [last])
        .unwrap();
}

fn library_id(conn: &rusqlite::Connection) -> String {
    conn.query_row("SELECT library_id FROM library_state", [], |row| row.get(0))
        .unwrap()
}

// What a rule gives among the tracks of the files numbered past `after`, of
// the library of `id`
fn arrivals(conn: &mut rusqlite::Connection, text: &str, id: &str, after: i64) -> Arrivals {
    arrivals_up_to(conn, text, id, after, None)
}

// The same, up to `up_to` if it's given
fn arrivals_up_to(
    conn: &mut rusqlite::Connection,
    text: &str,
    id: &str,
    after: i64,
    up_to: Option<i64>,
) -> Arrivals {
    arrivals_while_away(conn, text, id, (after, up_to), &[])
}

// The same while the music folders `away` are away, and hidden
fn arrivals_while_away(
    conn: &mut rusqlite::Connection,
    text: &str,
    id: &str,
    (after, up_to): (i64, Option<i64>),
    away: &[PathBuf],
) -> Arrivals {
    let query = Query::parse(text, Mode::Rule);
    assert!(!query.has_errors(), "{text}: {:?}", query.problems());
    let run = RuleRun {
        query: &query,
        sources: None,
        hidden: away,
        among: Among::ArrivedAfter {
            library_id: id,
            after,
            up_to,
            away,
        },
        context: Context { now: NOW },
    };
    query_rule_arrivals(conn, run, &mut StdRng::seed_from_u64(0)).unwrap()
}

fn arrival_names(arrivals: &Arrivals) -> Vec<String> {
    names(&RuleTracks {
        paths: arrivals.paths.clone(),
        ..RuleTracks::default()
    })
}

// A track of a file that changed, numbered `number`, whose row before the
// change had the text `search`
fn changed(conn: &rusqlite::Connection, row: &Row, number: i64, search: &str) {
    conn.execute(
        "INSERT INTO changed_tracks (path, number, search, fields, added, album_id)
         VALUES (?1, ?2, ?3, '', 0, ?4)",
        rusqlite::params![row.path.as_bytes(), number, search, row.album],
    )
    .unwrap();
    conn.execute(
        "UPDATE library_state SET last_arrival = MAX(last_arrival, ?1)",
        [number],
    )
    .unwrap();
}

// The album of a work that comes in after an arrangement of it, which is a
// favorite, makes the work one with the arrangement, so a queue that
// follows the favorite works takes in its tracks
#[test]
fn the_work_of_a_favorite_arrangement_arrives_with_it() {
    let mut conn = arranged_partita();
    let id = library_id(&conn);
    arrived(
        &conn,
        &[
            ("/m/piano/01", 1),
            ("/m/pianos/01", 2),
            ("/m/cello/01", 3),
            ("/m/violin/01", 4),
        ],
    );
    crate::library::TEST_SEARCH_STATS.set(SearchStats {
        favorite_works: HashSet::from(["busoni".to_string()]),
        ..SearchStats::default()
    });
    let rule = "is:favorite-work has:work by:whole-work";
    assert_eq!(
        arrival_names(&arrivals(&mut conn, rule, &id, 3)),
        ["violin1"]
    );
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

// A file tagged again comes in once the rule takes it, and it didn't
// before; one that the rule took before stays out, as one taken out of the
// queue by hand would come back
#[test]
fn a_track_tagged_again_arrives_once_the_rule_takes_it() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("A", 2).found_by("bach"),
        Row::new("B", 1).found_by("bach"),
        Row::new("C", 1),
    ];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A1 didn't match before, A2 did, C1 doesn't now; B1 changed before
    // the number the queue has
    changed(&conn, &rows[2], 1, "all b1");
    changed(&conn, &rows[0], 2, "all a1");
    changed(&conn, &rows[1], 3, "all a2 bach");
    changed(&conn, &rows[3], 4, "all c1 bach");
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "bach by:track", &id, 1)),
        ["A1"]
    );
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "bach by:album", &id, 1)),
        ["A1"]
    );
    // Up to a number, and none past the last
    assert!(
        arrivals_up_to(&mut conn, "bach by:track", &id, 2, Some(3))
            .paths
            .is_empty()
    );
    assert!(
        arrivals(&mut conn, "bach by:track", &id, 4)
            .paths
            .is_empty()
    );
    // A whole album that the rule took before, through A2, doesn't come in
    assert!(
        arrivals(&mut conn, "bach by:whole-album", &id, 1)
            .paths
            .is_empty()
    );
}

// A following goes by what it last saw: the first change past its number.
// A track that came in, was taken out by hand, and is tagged again stays
// out, though an earlier change, which a following behind it still needs,
// didn't match
#[test]
fn a_track_tagged_twice_goes_by_its_first_change_since_the_number() {
    let rows = [Row::new("F", 1).found_by("bach")];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    changed(&conn, &rows[0], 5, "all f1 handel");
    changed(&conn, &rows[0], 6, "all f1 bach");
    // Behind both changes, it comes in once; past the first, it was in
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "bach by:track", &id, 4)),
        ["F1"]
    );
    assert!(
        arrivals(&mut conn, "bach by:track", &id, 5)
            .paths
            .is_empty()
    );
}

// A track whose tags couldn't be read, which is in no album, wasn't taken
// by the rule, even one that takes every track
#[test]
fn a_track_without_tags_before_its_change_comes_in() {
    let rows = [Row::new("A", 1)];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    conn.execute(
        "INSERT INTO changed_tracks (path, number, search, fields, added, album_id)
         VALUES (?1, 1, '', '', 0, NULL)",
        [rows[0].path.as_bytes()],
    )
    .unwrap();
    conn.execute("UPDATE library_state SET last_arrival = 1", [])
        .unwrap();
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "by:track", &id, 0)),
        ["A1"]
    );
}

// In the middle of a scan, a track it read again already, whose change is
// numbered past the number given, is taken as it was before, so that the
// album it's in isn't taken as one that was in
#[test]
fn a_change_past_the_number_counts_for_what_was_in() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("A", 2).found_by("bach"),
    ];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    changed(&conn, &rows[0], 1, "all a1");
    changed(&conn, &rows[1], 2, "all a2");
    let got = arrivals_up_to(&mut conn, "bach by:whole-album", &id, 0, Some(1));
    assert_eq!(arrival_names(&got), ["A1", "A2"]);
}

// A track renamed as it changed is matched as it was, at its old path
#[test]
fn a_track_renamed_as_it_changed_goes_by_its_old_path() {
    let rows = [Row::new("A", 1).found_by("bach")];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    conn.execute(
        "INSERT INTO changed_tracks (path, old_path, number, search, fields, added, album_id)
         VALUES (?1, ?2, 1, 'all a1 bach', '', 0, 'A')",
        rusqlite::params![rows[0].path.as_bytes(), b"/elsewhere/old.flac".as_slice()],
    )
    .unwrap();
    conn.execute("UPDATE library_state SET last_arrival = 1", [])
        .unwrap();
    // Bach before as now, but in another folder before
    assert!(
        arrivals(&mut conn, "bach by:track", &id, 0)
            .paths
            .is_empty()
    );
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "path:/music by:track", &id, 0)),
        ["A1"]
    );
}

// A track renamed without a change to its tags isn't new to a rule that
// reads the play stats, whether they're still at its old path or moved
// to its new one: what it was is read with the stats of its new path, as
// what it is
#[test]
fn a_renamed_track_is_matched_with_its_own_stats_before_and_after() {
    let rows = [Row::new("A", 1)];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    let old = "/elsewhere/old.flac";
    conn.execute(
        "INSERT INTO changed_tracks (path, old_path, number, search, fields, added, album_id)
         VALUES (?1, ?2, 1, 'all a1', '', 0, 'A')",
        rusqlite::params![rows[0].path.as_bytes(), old.as_bytes()],
    )
    .unwrap();
    conn.execute("UPDATE library_state SET last_arrival = 1", [])
        .unwrap();
    let stats_at = |path: &str| {
        crate::library::TEST_SEARCH_STATS.set(SearchStats {
            heard: [(
                uri(path),
                TrackStats {
                    plays: 3,
                    last_heard: NOW - DAY,
                },
            )]
            .into(),
            ..Default::default()
        });
    };
    // Not moved yet, and moved
    for path in [old, rows[0].path.as_str()] {
        stats_at(path);
        assert!(
            arrivals(&mut conn, "plays:0 by:track", &id, 0)
                .paths
                .is_empty(),
            "{path}"
        );
        assert!(
            arrivals(&mut conn, "plays:1.. by:track", &id, 0)
                .paths
                .is_empty(),
            "{path}"
        );
    }
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

// Another file at a renamed track's old path since, which changed too, is
// matched with its own stats before its change, not the renamed track's
#[test]
fn a_file_at_a_renamed_tracks_old_path_reads_its_own_stats() {
    let rows = [Row::new("A", 1), Row::new("B", 1)];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A1 was at B1's path, where another file is since
    conn.execute(
        "INSERT INTO changed_tracks (path, old_path, number, search, fields, added, album_id)
         VALUES (?1, ?2, 1, 'all a1', '', 0, 'A')",
        rusqlite::params![rows[0].path.as_bytes(), rows[1].path.as_bytes()],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO changed_tracks (path, number, search, fields, added, album_id)
         VALUES (?1, 2, 'all b1', '', 0, 'B')",
        [rows[1].path.as_bytes()],
    )
    .unwrap();
    conn.execute("UPDATE library_state SET last_arrival = 2", [])
        .unwrap();
    // A1 was heard, B1 never was: neither is new to a rule of the unheard
    crate::library::TEST_SEARCH_STATS.set(SearchStats {
        heard: [(
            uri(&rows[0].path),
            TrackStats {
                plays: 3,
                last_heard: NOW - DAY,
            },
        )]
        .into(),
        ..Default::default()
    });
    assert!(
        arrivals(&mut conn, "plays:0 by:track", &id, 0)
            .paths
            .is_empty()
    );
    crate::library::TEST_SEARCH_STATS.set(SearchStats::default());
}

#[test]
fn a_whole_album_that_starts_to_match_comes_in_whole() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("A", 2),
        Row::new("A", 3),
        Row::new("B", 1).found_by("bach"),
        Row::new("B", 2),
    ];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A1 starts to match, and A has no other track that did; B1 changed,
    // but B2 didn't, and doesn't match either
    changed(&conn, &rows[0], 1, "all a1");
    changed(&conn, &rows[3], 2, "all b1 bach");
    assert_eq!(
        arrival_names(&arrivals(&mut conn, "bach by:whole-album", &id, 0)),
        ["A1", "A2", "A3"]
    );
    // An album with a track that matched before and wasn't changed
    let mut conn = library(&rows);
    let id = library_id(&conn);
    changed(&conn, &rows[4], 1, "all b2");
    assert!(
        arrivals(&mut conn, "bach by:whole-album", &id, 0)
            .paths
            .is_empty()
    );
}

#[test]
fn only_the_tracks_that_came_in_since_the_number_arrive() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("A", 2).found_by("bach"),
        Row::new("B", 1).found_by("bach"),
        Row::new("C", 1),
    ];
    let mut conn = library(&rows);
    // A1 was there before, A2 came in after the number the queue has, as
    // did B1 and C1, which the rule doesn't find; a file whose tags
    // couldn't be read yet waits
    arrived(
        &conn,
        &[
            (&rows[0].path, 1),
            (&rows[1].path, 2),
            (&rows[2].path, 3),
            (&rows[3].path, 4),
            ("/music/D/01.flac", crate::library::seen::WAITING),
        ],
    );
    let id = library_id(&conn);
    let got = arrivals(&mut conn, "bach sort:-album by:track", &id, 1);
    // In the rule's order
    assert_eq!(arrival_names(&got), ["B1", "A2"]);
    assert_eq!(
        (got.library_id.as_str(), got.last_arrival),
        (id.as_str(), 4)
    );

    // Nothing more once the queue has the last number
    let got = arrivals(&mut conn, "bach by:track", &id, 4);
    assert!(got.paths.is_empty());
    assert_eq!(got.last_arrival, 4);

    // Only those up to a number, as for the tracks that wait to be added
    let got = arrivals_up_to(&mut conn, "bach sort:-album by:track", &id, 1, Some(2));
    assert_eq!(arrival_names(&got), ["A2"]);
}

// A whole unit gives only its tracks that came in, even those that don't
// match, as the others are in the queue already, or were taken out of it
#[test]
fn a_whole_album_gives_its_new_track() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("A", 2),
        Row::new("A", 3),
        Row::new("B", 1),
    ];
    let mut conn = library(&rows);
    arrived(
        &conn,
        &[
            (&rows[0].path, 1),
            (&rows[1].path, 2),
            (&rows[2].path, 3),
            (&rows[3].path, 4),
        ],
    );
    let id = library_id(&conn);
    let got = arrivals(&mut conn, "bach by:whole-album", &id, 1);
    assert_eq!(arrival_names(&got), ["A2", "A3"]);
    // By album, only the tracks that match make the unit
    let got = arrivals(&mut conn, "bach by:album", &id, 1);
    assert!(got.paths.is_empty());
}

// The numbers are on the files, so a track of a CUE sheet, whose path is
// under its sheet, goes by the sheet's
#[test]
fn the_tracks_of_a_sheet_arrive_by_its_number() {
    let rows = [Row::new("A", 1), Row::new("A", 2), Row::new("B", 1)];
    let mut conn = library(&rows);
    conn.execute(
        "UPDATE tracks SET file = ?1 WHERE album = 'A'",
        [b"/music/A/album.cue".as_slice()],
    )
    .unwrap();
    arrived(&conn, &[(&rows[2].path, 1), ("/music/A/album.cue", 2)]);
    let id = library_id(&conn);
    let got = arrivals(&mut conn, "by:track", &id, 1);
    assert_eq!(arrival_names(&got), ["A1", "A2"]);
}

// A database made again has another id, and one put back from a backup can
// be behind the queue's number: their numbers aren't the queue's, so
// nothing comes in, and the queue takes the library's id and number
#[test]
fn another_library_brings_nothing() {
    let rows = [Row::new("A", 1), Row::new("A", 2)];
    let mut conn = library(&rows);
    arrived(&conn, &[(&rows[0].path, 1), (&rows[1].path, 2)]);
    let id = library_id(&conn);

    let got = arrivals(&mut conn, "by:track", "another", 0);
    assert!(got.paths.is_empty());
    assert_eq!(
        (got.library_id.as_str(), got.last_arrival),
        (id.as_str(), 2)
    );

    let got = arrivals(&mut conn, "by:track", &id, 7);
    assert!(got.paths.is_empty());
    assert_eq!(got.last_arrival, 2);

    // Nor does a rule with a limit, which a newcomer would have to push a
    // track out of
    let got = arrivals(&mut conn, "limit:10 by:track", &id, 0);
    assert!(got.paths.is_empty());
}

#[test]
fn only_a_random_order_alone_is_one() {
    for (rule, random) in [
        ("sort:shuffle by:track", Some(SortBy::Shuffle)),
        ("sort:random by:album", Some(SortBy::Random)),
        ("pick:random by:track", Some(SortBy::Random)),
        ("pick:random sort:album by:track", None),
        ("sort:album,random by:track", None),
        ("by:track", None),
    ] {
        assert_eq!(
            random_order(&Query::parse(rule, Mode::Rule)),
            random,
            "{rule}"
        );
    }
}

// The offer of a whole album that came in through a retag, read again
// (`read_offer()`, with `up_to`) after a new file of that album came in past
// the offer's number: the new file doesn't make the album one that was in,
// so the album's tracks that wait in the offer are still there
#[test]
fn a_new_file_past_up_to_leaves_a_whole_album_in_the_offer() {
    let rows = [Row::new("A", 1).found_by("bach"), Row::new("A", 2)];
    let a3 = Row::new("A", 3).found_by("bach");
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A1 was retagged to bach at 2: the run after it gives A whole, which is
    // what the offer (1, 2] holds
    changed(&conn, &rows[0], 2, "all a1");
    let first = arrivals(&mut conn, "bach by:whole-album", &id, 1);
    assert_eq!(arrival_names(&first), ["A1", "A2"]);
    // A3, a new file with bach, came in at 3, and the next run took it in
    insert(&conn, std::slice::from_ref(&a3));
    arrived(&conn, &[(&a3.path, 3)]);
    let next = arrivals(&mut conn, "bach by:whole-album", &id, 2);
    assert_eq!(arrival_names(&next), ["A3"]);
    // The offer read again, as after a restart
    let offer = arrivals_up_to(&mut conn, "bach by:whole-album", &id, 1, Some(2));
    assert_eq!(arrival_names(&offer), ["A1", "A2"]);
}

// The same in the middle of a scan: a new file the scan has written,
// numbered past the settled number, doesn't make the album one that was
// in. The retagged album comes in whole but for the new file, which comes
// in once the scan is over
#[test]
fn a_new_file_mid_scan_leaves_a_retagged_album_coming_in() {
    let rows = [Row::new("A", 1).found_by("bach"), Row::new("A", 2)];
    let a3 = Row::new("A", 3).found_by("bach");
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A scan before retagged A1 (change 2); a new scan started, which has
    // written A3 (number 3) already
    changed(&conn, &rows[0], 2, "all a1");
    let numbering = seen::Numbering::start(&conn).unwrap();
    insert(&conn, std::slice::from_ref(&a3));
    arrived(&conn, &[(&a3.path, 3)]);
    let mid = arrivals(&mut conn, "bach by:whole-album", &id, 1);
    assert_eq!(arrival_names(&mid), ["A1", "A2"]);
    assert_eq!(mid.last_arrival, 2);
    drop(numbering);
    let after = arrivals(&mut conn, "bach by:whole-album", &id, mid.last_arrival);
    assert_eq!(arrival_names(&after), ["A3"]);
}

// An album that starts to match comes in whole, even if a new file of it,
// which comes in by itself, was edited since: matching before the edit
// doesn't make the album one that was in. Nor does the edit of a new file
// make its album, which never matched, one that changed
#[test]
fn a_retagged_album_comes_in_whole_though_its_new_file_was_edited() {
    let rows = [Row::new("A", 1).found_by("bach"), Row::new("A", 2)];
    let a3 = Row::new("A", 3).found_by("bach");
    let rule = "bach by:whole-album";
    let mut conn = library(&rows);
    let id = library_id(&conn);
    // A1 was retagged (change 2), then A3 came in (number 3) and was
    // edited (change 4), matching all along
    changed(&conn, &rows[0], 2, "all a1");
    insert(&conn, std::slice::from_ref(&a3));
    arrived(&conn, &[(&a3.path, 3)]);
    changed(&conn, &a3, 4, "all a3 bach");
    // As for an offer of the tracks before A3, which a playlist that
    // isn't selected takes in later
    let offer = arrivals_up_to(&mut conn, rule, &id, 1, Some(2));
    assert_eq!(arrival_names(&offer), ["A1", "A2"]);
    assert_eq!(
        arrival_names(&arrivals(&mut conn, rule, &id, 1)),
        ["A1", "A2", "A3"]
    );

    let rows = [Row::new("A", 1), Row::new("A", 2)];
    let mut conn = library(&rows);
    let id = library_id(&conn);
    insert(&conn, std::slice::from_ref(&a3));
    arrived(&conn, &[(&a3.path, 3)]);
    assert_eq!(arrival_names(&arrivals(&mut conn, rule, &id, 1)), ["A3"]);
    changed(&conn, &a3, 4, "all a3 bach");
    assert_eq!(arrival_names(&arrivals(&mut conn, rule, &id, 1)), ["A3"]);
}

// A new file in a music folder that's away when a run happens, B1, can't
// come in: the run stops just below it, and so does its number, so that B1,
// and the file of another folder that came in after it, A2, both come in
// once B is back. Had the number gone past B1, it would never come in
#[test]
fn the_new_tracks_wait_for_a_music_folder_that_is_away() {
    let rows = [Row::new("A", 1), Row::new("B", 1), Row::new("A", 2)];
    let mut conn = library(&rows);
    arrived(
        &conn,
        &[(&rows[0].path, 1), (&rows[1].path, 2), (&rows[2].path, 3)],
    );
    let id = library_id(&conn);
    let b = [PathBuf::from("/music/B")];
    let away = arrivals_while_away(&mut conn, "by:track", &id, (1, None), &b);
    assert!(away.paths.is_empty());
    assert_eq!(away.last_arrival, 1);
    // Read again for an offer, it stops at the same place
    let offer = arrivals_while_away(&mut conn, "by:track", &id, (0, Some(3)), &b);
    assert_eq!(arrival_names(&offer), ["A1"]);
    assert_eq!(offer.last_arrival, 1);

    let back = arrivals(&mut conn, "by:track", &id, away.last_arrival);
    assert_eq!(arrival_names(&back), ["A2", "B1"]);
    assert_eq!(back.last_arrival, 3);
    // Another folder away, without a new file, stops nothing
    let other = [PathBuf::from("/music/C")];
    let run = arrivals_while_away(&mut conn, "by:track", &id, (1, None), &other);
    assert_eq!(arrival_names(&run), ["A2", "B1"]);
}

// The same for a track of the folder that changed before it went away:
// the change is numbered, and the run stops below it too
#[test]
fn a_change_in_a_music_folder_that_is_away_waits_for_it() {
    let rows = [
        Row::new("A", 1).found_by("bach"),
        Row::new("B", 1).found_by("bach"),
    ];
    let mut conn = library(&rows);
    arrived(&conn, &[(&rows[0].path, 1), (&rows[1].path, 2)]);
    let id = library_id(&conn);
    // B1 was retagged to bach at 3, and A1 at 4
    changed(&conn, &rows[1], 3, "all b1");
    changed(&conn, &rows[0], 4, "all a1");
    let b = [PathBuf::from("/music/B")];
    let away = arrivals_while_away(&mut conn, "bach by:track", &id, (2, None), &b);
    assert!(away.paths.is_empty());
    assert_eq!(away.last_arrival, 2);
    let back = arrivals(&mut conn, "bach by:track", &id, away.last_arrival);
    assert_eq!(arrival_names(&back), ["A1", "B1"]);
}
