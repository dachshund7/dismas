// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::play_stats::tests::test_db;

const NOW: i64 = 1_800_000_000;

// A folder of its own for a test's copy
fn test_dir() -> PathBuf {
    glib::mkdtemp(std::env::temp_dir().join("dismas-moves-XXXXXX")).unwrap()
}

fn heard(conn: &mut Connection, uri: &str, ended: i64, counted: bool) -> i64 {
    let listen = Listen {
        uri: uri.to_string(),
        ended,
        heard: 300,
        counted,
        row: None,
    };
    insert_listen(conn, &listen).unwrap()
}

fn favorite(conn: &Connection, uri: &str, added: i64) {
    conn.execute(
        "INSERT INTO favorites (uri, added) VALUES (?1, ?2)",
        params![uri, added],
    )
    .unwrap();
}

fn to(old: &str, new: &str) -> UriMove {
    UriMove {
        old: old.to_string(),
        new: new.to_string(),
        album_id: None,
    }
}

fn run(conn: &mut Connection, dir: &Path, moves: &[UriMove]) -> usize {
    move_in(conn, dir, moves, history_generation(), NOW).unwrap()
}

fn totals(conn: &Connection, uri: &str) -> Option<(i64, i64, i64)> {
    conn.query_row(
        "SELECT plays, heard, last_played FROM totals WHERE uri = ?1",
        [uri],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )
    .optional()
    .unwrap()
}

fn listens(conn: &Connection) -> Vec<(i64, String)> {
    conn.prepare("SELECT rowid, uri FROM listens ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
        row.get(0)
    })
    .unwrap()
}

// A move keeps the rows, with their numbers, which order the listens and
// the favorites of a second
#[test]
fn a_move_rewrites_the_rows_in_place() {
    let dir = test_dir();
    let mut conn = test_db();
    let first = heard(&mut conn, "old", NOW - 20, true);
    let other = heard(&mut conn, "other", NOW - 20, true);
    let second = heard(&mut conn, "old", NOW - 10, false);
    favorite(&conn, "old", 5);
    assert_eq!(run(&mut conn, &dir, &[to("old", "new")]), 1);
    assert_eq!(
        listens(&conn),
        [
            (first, "new".to_string()),
            (other, "other".to_string()),
            (second, "new".to_string())
        ]
    );
    assert_eq!(totals(&conn, "old"), None);
    assert_eq!(totals(&conn, "new"), Some((1, 600, NOW - 10)));
    let favorites: Vec<(String, i64)> = conn
        .prepare("SELECT uri, added FROM favorites")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(favorites, [("new".to_string(), 5)]);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Stats at both URIs are added up, with the later last play, as writing
// them at the new URI would have; the heart keeps the earlier time. Two
// old URIs can go into one
#[test]
fn a_move_onto_a_track_with_stats_merges_them() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "a", NOW - 30, true);
    heard(&mut conn, "b", NOW - 5, true);
    heard(&mut conn, "new", NOW - 20, true);
    heard(&mut conn, "new", NOW - 15, false);
    favorite(&conn, "a", 30);
    favorite(&conn, "new", 10);
    favorite(&conn, "b", 20);
    assert_eq!(run(&mut conn, &dir, &[to("a", "new"), to("b", "new")]), 2);
    assert_eq!(totals(&conn, "new"), Some((3, 1200, NOW - 5)));
    assert_eq!(count(&conn, "totals"), 1);
    let added: i64 = conn
        .query_row("SELECT added FROM favorites WHERE uri = 'new'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!((added, count(&conn, "favorites")), (10, 1));
    assert!(listens(&conn).iter().all(|(_, uri)| uri == "new"));
    std::fs::remove_dir_all(&dir).unwrap();
}

// A favorite recording takes the new URI and the album id of the new file,
// unless the same recording is kept at it already; a favorite album its
// first track's new URI
#[test]
fn favorite_recordings_and_albums_follow_the_track() {
    let dir = test_dir();
    let mut conn = test_db();
    conn.execute_batch(
        "INSERT INTO favorite_recordings VALUES ('w', 'folder-a', 'old', 1);
         INSERT INTO favorite_recordings VALUES ('x', 'b', 'old', 1);
         INSERT INTO favorite_recordings VALUES ('x', 'b2', 'new', 1);
         INSERT INTO favorite_albums VALUES ('album', 'old', 1);",
    )
    .unwrap();
    let moved = UriMove {
        album_id: Some("folder-b".to_string()),
        ..to("old", "new")
    };
    assert_eq!(run(&mut conn, &dir, &[moved]), 1);
    let recordings: Vec<(String, String, String)> = conn
        .prepare(
            "SELECT work_key, album_id, uri FROM favorite_recordings ORDER BY work_key, album_id",
        )
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let row = |w: &str, a: &str, u: &str| (w.to_string(), a.to_string(), u.to_string());
    assert_eq!(
        recordings,
        [
            row("w", "folder-b", "new"),
            row("x", "b2", "new"),
            row("x", "folder-b", "new")
        ]
    );
    let album: String = conn
        .query_row("SELECT uri FROM favorite_albums", [], |row| row.get(0))
        .unwrap();
    assert_eq!(album, "new");
    std::fs::remove_dir_all(&dir).unwrap();
}

// A run again, or one with nothing at the old URIs, writes nothing, as a
// write empties what searches keep of the stats
#[test]
fn a_run_with_nothing_to_move_writes_nothing() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    assert_eq!(run(&mut conn, &dir, &[to("old", "new")]), 1);
    let changes = conn.total_changes();
    assert_eq!(run(&mut conn, &dir, &[to("old", "new")]), 0);
    assert_eq!(run(&mut conn, &dir, &[to("none", "new")]), 0);
    assert_eq!(conn.total_changes(), changes);
    std::fs::remove_dir_all(&dir).unwrap();
}

// The journal has what each side had, NULL for nothing, and the listens
// by their numbers: enough to take a run back
#[test]
fn the_journal_can_take_a_run_back() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "a", NOW - 30, true);
    heard(&mut conn, "new", NOW - 20, false);
    favorite(&conn, "a", 30);
    heard(&mut conn, "b", NOW - 10, true);
    let before = (
        listens(&conn),
        totals(&conn, "a"),
        totals(&conn, "b"),
        totals(&conn, "new"),
    );
    assert_eq!(
        run(&mut conn, &dir, &[to("a", "new"), to("b", "elsewhere")]),
        2
    );
    let sides: Vec<(Option<i64>, Option<i64>, Option<i64>)> = conn
        .prepare("SELECT old_plays, new_plays, new_favorited FROM uri_moves ORDER BY rowid")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(sides, [(Some(1), Some(0), None), (Some(1), None, None)]);
    take_back(&mut conn, 1).unwrap();
    let after = (
        listens(&conn),
        totals(&conn, "a"),
        totals(&conn, "b"),
        totals(&conn, "new"),
    );
    assert_eq!(after, before);
    assert_eq!(count(&conn, "favorites"), 1);
    assert_eq!(count(&conn, "uri_moves"), 0);
    std::fs::remove_dir_all(&dir).unwrap();
}

// The journal keeps a year of runs, by its own time as the log does, see
// `kept_from()`: runs a week apart go after a year; a run at a time set
// ahead drops a week of them at most, and one at a time set back drops
// nothing, nor itself
#[test]
fn the_journal_keeps_about_a_year_of_runs() {
    let dir = test_dir();
    let mut conn = test_db();
    let run_at = |conn: &mut Connection, week: i64, time: i64| {
        let (old, new) = (format!("old{week}"), format!("new{week}"));
        heard(conn, &old, time - 20, true);
        move_in(conn, &dir, &[to(&old, &new)], history_generation(), time).unwrap();
    };
    for week in 0..60 {
        run_at(&mut conn, week, NOW + week * 7 * DAY);
    }
    let runs = |conn: &Connection| -> Vec<i64> {
        conn.prepare("SELECT run FROM uri_moves ORDER BY run")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    // 52 weeks back are 364 days, 53 are 371
    assert_eq!(runs(&conn), (8..=60).collect::<Vec<_>>());
    // Two years on is a stretch of a week, which takes the oldest run
    // past the year: a year back by the clock would take them all
    run_at(&mut conn, 60, NOW + (59 * 7 + 2 * 365) * DAY);
    assert_eq!(runs(&conn), (9..=61).collect::<Vec<_>>());
    // In 2000
    run_at(&mut conn, 61, 946_684_800);
    assert_eq!(runs(&conn), (9..=62).collect::<Vec<_>>());
    std::fs::remove_dir_all(&dir).unwrap();
}

// Before the first move a copy of the file is made, once, with what it had
// before; without it, nothing moves
#[test]
fn a_copy_is_kept_before_the_first_move() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    heard(&mut conn, "other", NOW - 20, true);
    let copy = dir.join(COPY);
    run(&mut conn, &dir, &[to("old", "new")]);
    let copied = Connection::open(&copy).unwrap();
    assert_eq!(totals(&copied, "old"), Some((1, 300, NOW - 20)));
    assert!(!dir.join(format!("{COPY}.tmp")).exists());
    drop(copied);
    // Not again, once there's a journal
    std::fs::remove_file(&copy).unwrap();
    run(&mut conn, &dir, &[to("other", "elsewhere")]);
    assert!(!copy.exists());

    // Nowhere to make it, nothing moves
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    assert!(
        move_in(
            &mut conn,
            &dir.join("gone"),
            &[to("old", "new")],
            history_generation(),
            NOW
        )
        .is_err()
    );
    assert_eq!(totals(&conn, "old"), Some((1, 300, NOW - 20)));
    std::fs::remove_dir_all(&dir).unwrap();
}

// A crash between the commit of the first moves and the rename leaves the
// first copy under the name it's made in: the next run gives it its name
#[test]
fn a_first_copy_left_unnamed_is_named_by_the_next_run() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    heard(&mut conn, "other", NOW - 20, true);
    run(&mut conn, &dir, &[to("old", "new")]);
    let (copy, fresh) = (dir.join(COPY), dir.join(format!("{COPY}.tmp")));
    std::fs::rename(&copy, &fresh).unwrap();
    run(&mut conn, &dir, &[to("other", "elsewhere")]);
    assert!(!fresh.exists());
    let copied =
        Connection::open_with_flags(&copy, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(totals(&copied, "old"), Some((1, 300, NOW - 20)));
    assert_eq!(totals(&copied, "other"), Some((1, 300, NOW - 20)));
    drop(copied);
    std::fs::remove_dir_all(&dir).unwrap();
}

// Once there's a journal, a large run, as of a music folder moved whole,
// makes a copy of its own first, which only the next large run replaces;
// the first copy stays as it was, and Clear the Play History removes both
#[test]
fn a_copy_is_kept_before_a_large_run_of_moves() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "first", NOW - 30, true);
    run(&mut conn, &dir, &[to("first", "first-new")]);
    let first = std::fs::read(dir.join(COPY)).unwrap();
    let large = dir.join(LARGE_COPY);
    let olds: Vec<String> = (0..LARGE_RUN).map(|i| format!("old{i}")).collect();
    for old in &olds {
        heard(&mut conn, old, NOW - 20, true);
    }
    // One short of large
    let moves: Vec<UriMove> = olds
        .iter()
        .map(|old| to(old, &format!("{old}-new")))
        .collect();
    assert_eq!(run(&mut conn, &dir, &moves[..LARGE_RUN - 1]), LARGE_RUN - 1);
    assert!(!large.exists());
    // Large: the copy has what was there before it
    heard(&mut conn, "last", NOW - 20, true);
    let mut moves: Vec<UriMove> = olds
        .iter()
        .map(|old| to(&format!("{old}-new"), &format!("{old}-newer")))
        .collect();
    moves.pop();
    moves.push(to("last", "last-new"));
    assert_eq!(run(&mut conn, &dir, &moves), LARGE_RUN);
    let copied =
        Connection::open_with_flags(&large, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert_eq!(totals(&copied, "old0-new"), Some((1, 300, NOW - 20)));
    assert_eq!(totals(&copied, "old0-newer"), None);
    drop(copied);
    assert!(!dir.join(format!("{LARGE_COPY}.tmp")).exists());
    assert_eq!(std::fs::read(dir.join(COPY)).unwrap(), first);
    // A small run leaves it
    let before = std::fs::read(&large).unwrap();
    run(&mut conn, &dir, &[to("last-new", "last-newer")]);
    assert_eq!(std::fs::read(&large).unwrap(), before);
    assert!(copy_files(&dir).contains(&large) && copy_files(&dir).contains(&dir.join(COPY)));
    std::fs::remove_dir_all(&dir).unwrap();
}

// A run that fails, as on a full disk, moves nothing and leaves the copies
// as they were: the one from before the last large run is still the way
// back from it
#[test]
fn a_run_that_fails_leaves_the_copies() {
    let dir = test_dir();
    let mut conn = test_db();
    let fail = |conn: &Connection, on: bool| {
        conn.execute_batch(if on {
            "CREATE TRIGGER fail BEFORE UPDATE ON listens
             BEGIN SELECT RAISE(ABORT, 'full'); END"
        } else {
            "DROP TRIGGER fail"
        })
        .unwrap();
    };
    let fails = |conn: &mut Connection, moves: &[UriMove]| {
        move_in(conn, &dir, moves, history_generation(), NOW).is_err()
    };
    let none_made = |name: &str| !dir.join(format!("{name}.tmp")).exists();
    heard(&mut conn, "first", NOW - 30, true);
    // The first move
    fail(&conn, true);
    assert!(fails(&mut conn, &[to("first", "first-new")]));
    assert!(!dir.join(COPY).exists() && none_made(COPY));
    fail(&conn, false);
    run(&mut conn, &dir, &[to("first", "first-new")]);
    // A large one, before any large copy, and after one
    let olds: Vec<String> = (0..LARGE_RUN).map(|i| format!("old{i}")).collect();
    for old in &olds {
        heard(&mut conn, old, NOW - 20, true);
    }
    let moves = |from: &str, to_end: &str| -> Vec<UriMove> {
        olds.iter()
            .map(|old| to(&format!("{old}{from}"), &format!("{old}{to_end}")))
            .collect()
    };
    let large = dir.join(LARGE_COPY);
    fail(&conn, true);
    assert!(fails(&mut conn, &moves("", "-new")));
    assert!(!large.exists() && none_made(LARGE_COPY));
    fail(&conn, false);
    assert_eq!(run(&mut conn, &dir, &moves("", "-new")), LARGE_RUN);
    let before = std::fs::read(&large).unwrap();
    fail(&conn, true);
    assert!(fails(&mut conn, &moves("-new", "-newer")));
    assert_eq!(std::fs::read(&large).unwrap(), before);
    assert!(none_made(LARGE_COPY));
    assert_eq!(totals(&conn, "old0-new"), Some((1, 300, NOW - 20)));
    std::fs::remove_dir_all(&dir).unwrap();
}

// A copy given its name after Clear the Play History started, once the
// moves were in, is removed, as it has what was cleared; otherwise it
// takes the place of the one before
#[test]
fn a_copy_named_after_a_clearing_is_removed() {
    let dir = test_dir();
    let copy = dir.join(LARGE_COPY);
    let fresh = dir.join(format!("{LARGE_COPY}.tmp"));
    std::fs::write(&copy, "before").unwrap();
    std::fs::write(&fresh, "after").unwrap();
    name_copy(&dir, &fresh, &copy, history_generation());
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "after");
    assert!(!fresh.exists());
    std::fs::write(&fresh, "cleared").unwrap();
    name_copy(&dir, &fresh, &copy, history_generation().wrapping_sub(1));
    assert!(!copy.exists() && !fresh.exists());
    std::fs::remove_dir_all(&dir).unwrap();
}

// The history cleared since the moves were worked out: nothing moves, and
// no copy is left of what was cleared
#[test]
fn a_history_cleared_meanwhile_moves_nothing() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    let generation = history_generation().wrapping_sub(1);
    assert_eq!(
        move_in(&mut conn, &dir, &[to("old", "new")], generation, NOW).unwrap(),
        0
    );
    assert!(!dir.join(COPY).exists() && !dir.join(format!("{COPY}.tmp")).exists());
    assert_eq!(totals(&conn, "old"), Some((1, 300, NOW - 20)));
    std::fs::remove_dir_all(&dir).unwrap();
}

// A file of a newer version can keep other tables by URI: nothing moves
#[test]
fn a_newer_file_is_left_alone() {
    let dir = test_dir();
    let mut conn = test_db();
    heard(&mut conn, "old", NOW - 20, true);
    conn.pragma_update(None, "user_version", SCHEMA_VERSION + 1)
        .unwrap();
    assert_eq!(run(&mut conn, &dir, &[to("old", "new")]), 0);
    assert_eq!(totals(&conn, "old"), Some((1, 300, NOW - 20)));
    std::fs::remove_dir_all(&dir).unwrap();
}

// Version 4 gains the journal, and keeps what it had
#[test]
fn version_4_gains_the_journal() {
    let mut conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE listens (uri TEXT NOT NULL, ended INTEGER NOT NULL,
                               heard INTEGER NOT NULL, counted INTEGER NOT NULL);
         INSERT INTO listens VALUES ('a', 1, 300, 1);
         PRAGMA user_version = 4;",
    )
    .unwrap();
    migrate(&mut conn).unwrap();
    assert_eq!(count(&conn, "listens"), 1);
    assert_eq!(count(&conn, "uri_moves"), 0);
}

// A listen saved while it goes on, whose file is renamed and its stats
// moved before it ends, ends at the row the move gave it, whatever URI the
// tracker still has: one listen, one play, at the new URI
#[test]
fn a_listen_moved_while_it_goes_on_is_one_play() {
    let dir = test_dir();
    let mut conn = test_db();
    let mut tracker = ListenTracker::default();
    tracker.start("old".to_string(), 600);
    tracker.advance(0, true);
    for position in 1..=250 {
        tracker.advance(position, true);
    }
    let saved = tracker.so_far(NOW - 100).unwrap();
    let tx = conn.transaction().unwrap();
    let id = write_listen(&tx, &saved).unwrap();
    tx.commit().unwrap();
    tracker.saved_as(SavedRow {
        id,
        ended: NOW - 100,
    });
    run(&mut conn, &dir, &[to("old", "new")]);
    for position in 251..=400 {
        tracker.advance(position, true);
    }
    let ended = tracker.finish(NOW).unwrap();
    assert_eq!(ended.uri, "old");
    let tx = conn.transaction().unwrap();
    write_listen(&tx, &ended).unwrap();
    tx.commit().unwrap();
    assert_eq!(count(&conn, "listens"), 1);
    assert_eq!(totals(&conn, "old"), None);
    assert_eq!(totals(&conn, "new"), Some((1, 400, NOW)));

    // The tracker followed the track first: the same
    let mut conn = test_db();
    let tx = conn.transaction().unwrap();
    let id = write_listen(&tx, &Listen { row: None, ..saved }).unwrap();
    tx.commit().unwrap();
    tracker.start("old".to_string(), 600);
    tracker.saved_as(SavedRow {
        id,
        ended: NOW - 100,
    });
    tracker.follow("new".to_string());
    // Too short to log since it started again, so as it would end
    assert_eq!(tracker.finish(NOW), None);
    let later = Listen {
        uri: "new".to_string(),
        ended: NOW,
        heard: 400,
        counted: true,
        row: Some(SavedRow {
            id,
            ended: NOW - 100,
        }),
    };
    let tx = conn.transaction().unwrap();
    write_listen(&tx, &later).unwrap();
    tx.commit().unwrap();
    assert_eq!(count(&conn, "listens"), 1);
    // At the row's URI, which the next run moves
    run(&mut conn, &dir, &[to("old", "new")]);
    assert_eq!(totals(&conn, "old"), None);
    assert_eq!(totals(&conn, "new").map(|(plays, ..)| plays), Some(1));
    std::fs::remove_dir_all(&dir).unwrap();
}

// The URIs plays.db keeps something by, from each of its tables
#[test]
fn the_stats_are_kept_by_these_uris() {
    let mut conn = test_db();
    heard(&mut conn, "listened", NOW - 20, true);
    favorite(&conn, "favorite", 1);
    conn.execute_batch(
        "INSERT INTO favorite_recordings VALUES ('w', 'a', 'recording', 1);
         INSERT INTO favorite_albums VALUES ('album', 'album-track', 1);
         INSERT INTO favorite_albums VALUES ('looked-up', NULL, 1);",
    )
    .unwrap();
    let mut uris = query_stat_uris(&conn).unwrap();
    uris.sort();
    assert_eq!(uris, ["album-track", "favorite", "listened", "recording"]);
}

// Seconds heard as hours and minutes, e.g. "3h04"
fn hours(seconds: i64) -> String {
    format!("{}h{:02}", seconds / 3600, seconds % 3600 / 60)
}

fn day(seconds: i64) -> String {
    glib::DateTime::from_unix_local(seconds)
        .ok()
        .and_then(|date| date.format("%Y-%m-%d").ok())
        .map_or_else(|| seconds.to_string(), |date| date.to_string())
}

// What one URI has in plays.db, as `print_moves` says it
fn describe(conn: &Connection, uri: &str) -> String {
    let totals = totals(conn, uri);
    let listens: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM listens WHERE uri = ?1",
            [uri],
            |row| row.get(0),
        )
        .unwrap();
    let favorite: Option<i64> = conn
        .query_row("SELECT added FROM favorites WHERE uri = ?1", [uri], |row| {
            row.get(0)
        })
        .optional()
        .unwrap();
    let mut text = match totals {
        Some((plays, heard, last)) => {
            format!("{plays} plays, {} heard, last {}", hours(heard), day(last))
        }
        None => "no plays".to_string(),
    };
    text.push_str(&format!(", {listens} listens, "));
    text.push_str(&favorite.map_or_else(
        || "not a favorite".to_string(),
        |added| format!("favorite since {}", day(added)),
    ));
    text
}

fn sums(conn: &Connection) -> (i64, i64, i64, i64) {
    conn.query_row(
        "SELECT (SELECT COALESCE(SUM(plays), 0) FROM totals),
                (SELECT COALESCE(SUM(heard), 0) FROM totals),
                (SELECT COUNT(*) FROM listens),
                (SELECT COUNT(*) FROM listens WHERE counted)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .unwrap()
}

type Snapshot = (
    Vec<(i64, String)>,
    Vec<(String, i64, i64, i64)>,
    Vec<(String, i64)>,
);

fn snapshot(conn: &Connection) -> Snapshot {
    let totals = conn
        .prepare("SELECT uri, plays, heard, last_played FROM totals ORDER BY uri")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let favorites = conn
        .prepare("SELECT uri, added FROM favorites ORDER BY uri")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    (listens(conn), totals, favorites)
}

// A dry run of the moves on copies of the user's files, which writes to
// neither: DISMAS_PLAYS_DB and DISMAS_LIBRARY_DB name them, made while
// Dismas is closed, with the music folders mounted, e.g.
// `sqlite3 ~/.local/share/dismas/plays.db "VACUUM INTO '/tmp/plays.db'"`.
// It prints what the files have, which of plays.db's URIs move and why the
// others don't, the moves the most worth a look first, what stays behind
// with plays or a heart, and then carries the moves out on another copy, in
// the temp folder, and checks that nothing was lost. The real files are
// refused
#[test]
#[ignore]
fn print_moves() {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};

    use gtk::{gio, prelude::FileExt};
    use rusqlite::OpenFlags;

    use crate::library::{self, Lookup};

    let path = |name: &str| -> PathBuf {
        let path = PathBuf::from(
            std::env::var_os(name).unwrap_or_else(|| panic!("{name} names a copy of the file")),
        );
        // The app's own files, and the Flatpak's
        let home = glib::home_dir();
        let real = [
            glib::user_data_dir().join("dismas"),
            home.join(".var/app/io.github.dachshund7.Dismas/data/dismas"),
            home.join(".var/app/io.github.dachshund7.Dismas.Devel/data/dismas"),
        ];
        let canonical = |path: &Path| path.canonicalize().ok();
        for dir in &real {
            for file in ["plays.db", "library.db"] {
                let real = canonical(&dir.join(file));
                assert!(
                    real.is_none() || canonical(&path) != real,
                    "{name} is the real {file}; give a copy of it"
                );
            }
        }
        path
    };
    let read_only =
        |path: &Path| Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    let plays_path = path("DISMAS_PLAYS_DB");
    let plays = read_only(&plays_path);
    let library = read_only(&path("DISMAS_LIBRARY_DB"));
    let version = |conn: &Connection| -> i32 {
        conn.pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap()
    };
    let rows = |conn: &Connection, table: &str| -> String {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get::<_, i64>(0)
        })
        .map_or_else(|_| "none".to_string(), |n| n.to_string())
    };

    println!("== Inputs");
    println!("plays.db version {}", version(&plays));
    for table in [
        "listens",
        "totals",
        "favorites",
        "favorite_recordings",
        "favorite_albums",
        "uri_moves",
    ] {
        println!("  {table}: {}", rows(&plays, table));
    }
    let has_seen: bool = library
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE name = 'seen_files')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(
        has_seen,
        "library.db is of version {}, which doesn't keep the files the library has had \
         (42 and later do): no rename can be told from it",
        version(&library)
    );
    println!("library.db version {}", version(&library));
    println!("  tracks: {}", rows(&library, "tracks"));
    let identities: i64 = library
        .query_row(
            "SELECT COUNT(*) FROM seen_files WHERE inode IS NOT NULL AND created > 0",
            [],
            |row| row.get(0),
        )
        .unwrap();
    println!("  seen files with an identity: {identities}");

    let uris = query_stat_uris(&plays).unwrap();
    let lookups = library::stat_lookups(&library, &uris).unwrap();
    let not_files = uris
        .iter()
        .filter(|uri| !uri.starts_with("file:") || gio::File::for_uri(uri).path().is_none())
        .count();
    println!("\n== Funnel");
    println!("URIs in plays.db: {}", uris.len());
    println!("  not files: {not_files}");
    println!(
        "  the library's tracks: {}",
        uris.len() - not_files - lookups.len()
    );
    println!("  others: {}", lookups.len());
    let mut reasons: std::collections::BTreeMap<&str, usize> = Default::default();
    for (_, lookup) in &lookups {
        let reason = match lookup {
            Lookup::Moved(_) => "move",
            Lookup::NeverSeen => "never seen by the library",
            Lookup::NoIdentity => "no identity",
            Lookup::NoneHasIt => "no file has its identity",
            Lookup::Several(_) => "several files have its identity",
            Lookup::NoTrack(_) => "no track at the new path",
            Lookup::StillThere => "old file still there",
            Lookup::TargetChanged(_) => "the new file changed since",
            Lookup::NotLasting(_) => "filesystem not listed",
        };
        *reasons.entry(reason).or_default() += 1;
    }
    for (reason, n) in &reasons {
        println!("    {reason}: {n}");
    }
    for (uri, lookup) in &lookups {
        match lookup {
            Lookup::Several(paths) => println!("    several: {uri} -> {paths:?}"),
            Lookup::NotLasting(path) => println!("    not listed: {uri} -> {path:?}"),
            _ => (),
        }
    }

    let moves = library::uri_moves(&library, &lookups).unwrap();
    let path_of = |uri: &str| gio::File::for_uri(uri).path().unwrap_or_default();
    let merge = |moved: &UriMove| {
        totals(&plays, &moved.new).is_some()
            || plays
                .query_row(
                    "SELECT 1 FROM favorites WHERE uri = ?1",
                    [&moved.new],
                    |_| Ok(()),
                )
                .is_ok()
    };
    let flags = |moved: &UriMove| {
        let (old, new) = (path_of(&moved.old), path_of(&moved.new));
        let mut flags = Vec::new();
        if merge(moved) {
            flags.push("MERGE");
        }
        if old.extension() != new.extension() {
            flags.push("extension changed");
        }
        if old.parent() != new.parent() && old.file_name() != new.file_name() {
            flags.push("folder and name changed");
        }
        flags
    };
    // A folder renamed with the names of its files kept is told on one line
    let folder_only = |moved: &UriMove| {
        let (old, new) = (path_of(&moved.old), path_of(&moved.new));
        old.parent() != new.parent() && old.file_name() == new.file_name()
    };
    println!("\n== Moves: {}", moves.len());
    let (mut worth_a_look, mut plain): (Vec<&UriMove>, Vec<&UriMove>) = moves
        .iter()
        .partition(|moved| !flags(moved).is_empty() || !folder_only(moved));
    worth_a_look.sort_by_key(|moved| std::cmp::Reverse(flags(moved).len()));
    for moved in &worth_a_look {
        let new = path_of(&moved.new);
        println!("MOVE  {}", path_of(&moved.old).display());
        let flags = flags(moved);
        if flags.is_empty() {
            println!("  ->  {}", new.display());
        } else {
            println!("  ->  {}    [{}]", new.display(), flags.join("] ["));
        }
        println!("  old: {}", describe(&plays, &moved.old));
        println!("  new: {}", describe(&plays, &moved.new));
        let now: Option<(Option<String>, Option<String>, Option<String>)> = library
            .query_row(
                "SELECT artist, title, album FROM tracks WHERE path = ?1",
                [new.as_os_str().as_bytes()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .unwrap();
        if let Some((artist, title, album)) = now {
            println!(
                "  now: {} - {} ({})",
                artist.unwrap_or_default(),
                title.unwrap_or_default(),
                album.unwrap_or_default()
            );
        }
    }
    // Folders renamed with the names of their files kept, one line each
    plain.sort_by_key(|moved| moved.old.clone());
    let mut folders: std::collections::BTreeMap<(PathBuf, PathBuf), Vec<&UriMove>> =
        Default::default();
    for moved in plain {
        let (old, new) = (path_of(&moved.old), path_of(&moved.new));
        let key = (
            old.parent().map_or_default(Path::to_path_buf),
            new.parent().map_or_default(Path::to_path_buf),
        );
        folders.entry(key).or_default().push(moved);
    }
    for ((old, new), moved) in &folders {
        println!(
            "FOLDER {} -> {}: {} tracks",
            old.display(),
            new.display(),
            moved.len()
        );
        for moved in moved.iter().take(3) {
            println!(
                "  {}: {}",
                path_of(&moved.new)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy(),
                describe(&plays, &moved.old)
            );
        }
    }

    println!("\n== Left behind, with plays or a heart (the 30 most played)");
    let mut left: Vec<(i64, &String, &Lookup)> = lookups
        .iter()
        .filter(|(_, lookup)| !matches!(lookup, Lookup::Moved(_)))
        .filter_map(|(uri, lookup)| {
            let plays_of = totals(&plays, uri).map_or(0, |(plays, ..)| plays);
            let favorite = plays
                .query_row("SELECT 1 FROM favorites WHERE uri = ?1", [uri], |_| Ok(()))
                .is_ok();
            (plays_of > 0 || favorite).then_some((plays_of, uri, lookup))
        })
        .collect();
    left.sort_by_key(|(plays, ..)| std::cmp::Reverse(*plays));
    for (plays_of, uri, lookup) in left.iter().take(30) {
        println!(
            "  {plays_of} plays  {}  ({lookup:?})",
            path_of(uri).display()
        );
    }
    println!("  {} in all", left.len());

    println!("\n== Proof, on a copy in the temp folder");
    let dir = test_dir();
    let copy = dir.join("plays.db");
    std::fs::copy(&plays_path, &copy).unwrap();
    let mut conn = Connection::open(&copy).unwrap();
    migrate(&mut conn).unwrap();
    let library_uris: Vec<String> = {
        let mut stmt = library.prepare("SELECT path FROM tracks").unwrap();
        stmt.query_map([], |row| {
            Ok(PathBuf::from(std::ffi::OsString::from_vec(row.get(0)?)))
        })
        .unwrap()
        .map(|path| gio::File::for_path(path.unwrap()).uri().to_string())
        .collect()
    };
    let outcome = |conn: &Connection| -> (usize, usize) {
        let with_plays = library_uris
            .iter()
            .filter(|uri| totals(conn, uri).is_some_and(|(plays, ..)| plays > 0))
            .count();
        let favorites = library_uris
            .iter()
            .filter(|uri| {
                conn.query_row(
                    "SELECT 1 FROM favorites WHERE uri = ?1",
                    [uri.as_str()],
                    |_| Ok(()),
                )
                .is_ok()
            })
            .count();
        (with_plays, favorites)
    };
    let before = sums(&conn);
    let start = snapshot(&conn);
    let (plays_before, favorites_before) = outcome(&conn);
    let favorites_count = count(&conn, "favorites");
    let both_favorites = moves
        .iter()
        .filter(|moved| {
            let has = |uri: &str| {
                conn.query_row("SELECT 1 FROM favorites WHERE uri = ?1", [uri], |_| Ok(()))
                    .is_ok()
            };
            has(&moved.old) && has(&moved.new)
        })
        .count() as i64;
    let moved = move_in(&mut conn, &dir, &moves, history_generation(), now()).unwrap();
    let (plays_after, favorites_after) = outcome(&conn);
    println!("moved: {moved}");
    println!("library tracks with plays: {plays_before} -> {plays_after}");
    println!("favorites that are library tracks: {favorites_before} -> {favorites_after}");
    let check =
        |what: &str, holds: bool| println!("  [{}] {what}", if holds { "ok" } else { "FAILED" });
    check(
        "plays, heard and the listens add up as before",
        sums(&conn) == before,
    );
    check(
        "the favorites dropped by the merges of two hearts only",
        count(&conn, "favorites") == favorites_count - both_favorites,
    );
    let left_at_old = moves.iter().any(|moved| {
        conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM listens WHERE uri = ?1)
                 OR EXISTS (SELECT 1 FROM totals WHERE uri = ?1)
                 OR EXISTS (SELECT 1 FROM favorites WHERE uri = ?1)",
            [&moved.old],
            |row| row.get::<_, bool>(0),
        )
        .unwrap()
    });
    check("nothing is left at an old URI", !left_at_old);
    let changes = conn.total_changes();
    let again = move_in(&mut conn, &dir, &moves, history_generation(), now()).unwrap();
    check(
        "a second run writes nothing",
        again == 0 && conn.total_changes() == changes,
    );
    let run: Option<i64> = conn
        .query_row("SELECT MAX(run) FROM uri_moves", [], |row| row.get(0))
        .unwrap();
    if let Some(run) = run {
        take_back(&mut conn, run).unwrap();
        check(
            "taking the run back gives what there was",
            snapshot(&conn) == start,
        );
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// How long one run of 50,000 moves holds the write lock, as a top folder
// renamed under that many played tracks would: it must stay well under the
// busy timeout of 5 s, see `open()`
#[test]
#[ignore]
fn time_moves() {
    let dir = test_dir();
    let mut conn = test_db();
    let n = 50_000;
    {
        let tx = conn.transaction().unwrap();
        for i in 0..n {
            let uri = format!("old/{i}");
            tx.execute(
                "INSERT INTO listens (uri, ended, heard, counted) VALUES (?1, ?2, 300, 1)",
                params![uri, NOW - i],
            )
            .unwrap();
            tx.execute(
                "INSERT INTO totals (uri, plays, heard, last_played) VALUES (?1, 1, 300, ?2)",
                params![uri, NOW - i],
            )
            .unwrap();
        }
        tx.commit().unwrap();
    }
    let moves: Vec<UriMove> = (0..n)
        .map(|i| to(&format!("old/{i}"), &format!("new/{i}")))
        .collect();
    let start = std::time::Instant::now();
    assert_eq!(run(&mut conn, &dir, &moves), n as usize);
    println!("{n} moves: {} ms", start.elapsed().as_millis());
    std::fs::remove_dir_all(&dir).unwrap();
}
