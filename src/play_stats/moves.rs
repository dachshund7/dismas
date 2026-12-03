// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The play stats and the favorites of a track whose file was renamed or
//! moved into the music folders follow it to its new URI, see
//! `move_tracks()`, by what the library knows of the file, see
//! `library::stat_moves()`. plays.db can't be read again from anywhere,
//! so before the first move a copy of it is kept beside it, and another
//! before each large run of moves since, see `LARGE_COPY`; and each run
//! of moves is written in a journal, `uri_moves`, with what each side had
//! before. A move is a rewrite in place: the rows keep their numbers, which
//! order the listens and the favorites of one second, and which a listen
//! that goes on holds, see `SavedRow`.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use super::*;

// The copy of plays.db made before its first move, beside it
const COPY: &str = "plays-before-moves.db";

// The one made before each large run of moves since, as when a music
// folder was moved whole, the run that changes most of the file at once.
// The moves are made without a word, so a wrong one can be found long
// after, when the first copy is older still; and the journal doesn't put
// back the favorite recordings and albums. Only the next large run
// replaces it, once its moves are in: were every run to, it would soon be
// of the file after the large one
const LARGE_COPY: &str = "plays-before-large-move.db";

// How many tracks a run moves for it to be large: more than a tagger
// renames as it tags a few albums
const LARGE_RUN: usize = 200;

// A track's stats to move: from the URI plays.db keeps them by, as it has
// it, to its file's new one, with the album id the library gives the new
// file, which a favorite recording is kept by too, as it can be made from
// the album's folder
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UriMove {
    pub(crate) old: String,
    pub(crate) new: String,
    pub(crate) album_id: Option<String>,
}

// The URIs that plays.db keeps something by: the listens, the totals and
// the favorite tracks, recordings and albums
pub(crate) fn stat_uris() -> Vec<String> {
    with_connection(|conn| query_stat_uris(conn)).unwrap_or_else(|e| {
        warn!("Unable to read the play stats' tracks: {e}");
        Vec::new()
    })
}

pub(crate) fn query_stat_uris(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT uri FROM listens UNION SELECT uri FROM totals UNION SELECT uri FROM favorites
         UNION SELECT uri FROM favorite_recordings
         UNION SELECT uri FROM favorite_albums WHERE uri IS NOT NULL",
    )?;
    stmt.query_map([], |row| row.get(0))?.collect()
}

// Moves the stats of the tracks of `moves`, unless the history was cleared
// since they were worked out, at `generation`, or the file is of another
// version, which can keep other tables by URI. Nothing is written when
// nothing is at the old URIs, as a write empties what searches keep of the
// stats, see `writes()`. Before the first move, and before each large run
// since, see `LARGE_COPY`, a copy of the file is made beside it, and
// nothing moves if it can't be made. How many moved
pub(crate) fn move_tracks(moves: &[UriMove], generation: u64) -> rusqlite::Result<usize> {
    if moves.is_empty() {
        return Ok(0);
    }
    with_connection(|conn| move_in(conn, &data_dir(), moves, generation, now()))
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> rusqlite::Error + '_ {
    move |e| {
        warn!("Unable to keep a copy of the play stats in {path:?}: {e}");
        rusqlite::Error::InvalidPath(path.to_path_buf())
    }
}

// The same, with the copy in `dir`, at `now`. The copy is written under a
// name of its own first, as `VACUUM INTO` refuses a file that's there, and
// can't run in a transaction; it's given its name once the moves are in,
// see `name_copy()`, so that a run that fails, as on a full disk, leaves
// the copy from before the last large run, which is still the way back
// from it, rather than one of the file as it is
pub(super) fn move_in(
    conn: &mut Connection,
    dir: &Path,
    moves: &[UriMove],
    generation: u64,
    now: i64,
) -> rusqlite::Result<usize> {
    if !has_any(conn, moves)? {
        return Ok(0);
    }
    let journal_empty: bool =
        !conn.query_row("SELECT EXISTS (SELECT 1 FROM uri_moves)", [], |row| {
            row.get(0)
        })?;
    // A crash between the commit of the first moves and the rename left
    // the copy from before them under the name it's made in, which no
    // later run would give it, as the first copy is only made while the
    // journal is empty: then that's the one that's under it now. The runs
    // are one at a time, so this isn't a copy being made
    if !journal_empty {
        let (copy, fresh) = (dir.join(COPY), dir.join(format!("{COPY}.tmp")));
        if fresh.exists() && !copy.exists() {
            name_copy(dir, &fresh, &copy, generation);
        }
    }
    // Made again while nothing has moved, so that it's of the file as it
    // is before the first move, not as it was at a run that gave up, nor
    // one a clearing of the history couldn't remove; the rename replaces it.
    // Once there's a journal, before a large run, under a name of its own
    let name = if journal_empty {
        Some(COPY)
    } else if moves.len() >= LARGE_RUN {
        Some(LARGE_COPY)
    } else {
        None
    };
    // The copy, and the file it's made in first
    let copy = name.map(|name| (dir.join(name), dir.join(format!("{name}.tmp"))));
    if let Some((_, fresh)) = &copy {
        // A path that isn't UTF-8 would be written under another name, which
        // clearing the history wouldn't find
        let name = fresh
            .to_str()
            .ok_or_else(|| rusqlite::Error::InvalidPath(fresh.clone()))?;
        let _ = std::fs::remove_file(fresh);
        conn.execute("VACUUM INTO ?1", [name])?;
        std::fs::File::open(fresh)
            .and_then(|file| file.sync_all())
            .map_err(io_error(fresh))?;
        // In the folder before any move is in the file, so that a crash
        // after them leaves it, under its own name
        std::fs::File::open(dir)
            .and_then(|dir| dir.sync_all())
            .map_err(io_error(dir))?;
    }
    conn.set_prepared_statement_cache_capacity(32);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let version: i32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != SCHEMA_VERSION || history_generation() != generation {
        if let Some((_, fresh)) = &copy {
            let _ = std::fs::remove_file(fresh);
        }
        return Ok(0);
    }
    let moved = apply_moves(&tx, moves, now).and_then(|moved| tx.commit().map(|()| moved));
    if let Some((copy, fresh)) = &copy {
        match moved {
            Ok(_) => name_copy(dir, fresh, copy, generation),
            Err(_) => {
                let _ = std::fs::remove_file(fresh);
            }
        }
    }
    moved
}

// Gives the copy made before a run of moves, `fresh`, its name, once they're
// in: over the one before it, which the run replaces. Clear the Play
// History can have run since the transaction was over, and removed the
// copies before this one has its name: it changes the generation before
// it removes any, so either it removes this one after, or it's removed
// here, as it has what was cleared. That holds as the runs are one at a
// time, see `Window::follow_renames()`. A clearing that failed once it had
// changed the generation removes it too, as removing it was asked for. A
// crash before the rename leaves the copy under its own name, which a
// clearing removes; the moves stay in. The next large copy made under it
// replaces it, and the first copy is given its name by the next run, see
// `move_in()`. It's too late to give them up, so nothing here fails
fn name_copy(dir: &Path, fresh: &Path, copy: &Path, generation: u64) {
    if let Err(e) = std::fs::rename(fresh, copy) {
        warn!("Unable to keep a copy of the play stats in {copy:?}: {e}");
    }
    if let Err(e) = std::fs::File::open(dir).and_then(|dir| dir.sync_all()) {
        warn!("Unable to keep a copy of the play stats in {dir:?}: {e}");
    }
    if history_generation() != generation {
        for path in [copy, fresh] {
            if let Err(e) = crate::utils::remove_if_exists(path) {
                warn!("Unable to remove {path:?}: {e}");
            }
        }
    }
}

// Whether plays.db has anything at the old URIs
fn has_any(conn: &Connection, moves: &[UriMove]) -> rusqlite::Result<bool> {
    let mut stmt = conn.prepare(
        "SELECT EXISTS (SELECT 1 FROM listens WHERE uri = ?1)
             OR EXISTS (SELECT 1 FROM totals WHERE uri = ?1)
             OR EXISTS (SELECT 1 FROM favorites WHERE uri = ?1)
             OR EXISTS (SELECT 1 FROM favorite_recordings WHERE uri = ?1)
             OR EXISTS (SELECT 1 FROM favorite_albums WHERE uri = ?1)",
    )?;
    for moved in moves {
        if stmt.query_row([&moved.old], |row| row.get::<_, bool>(0))? {
            return Ok(true);
        }
    }
    Ok(false)
}

// What one side of a move had: its totals, its plays, the seconds heard
// and its last play, and when it was marked a favorite
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Side {
    totals: Option<[i64; 3]>,
    favorited: Option<i64>,
}

fn side(tx: &rusqlite::Transaction, uri: &str) -> rusqlite::Result<Side> {
    let totals = tx
        .prepare_cached("SELECT plays, heard, last_played FROM totals WHERE uri = ?1")?
        .query_row([uri], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]))
        .optional()?;
    let favorited = tx
        .prepare_cached("SELECT added FROM favorites WHERE uri = ?1")?
        .query_row([uri], |row| row.get(0))
        .optional()?;
    Ok(Side { totals, favorited })
}

// Moves each track's stats to its new URI, in `tx`: its listens; its
// totals, added to those of the new URI, with the later last play, as
// writing them at the new URI would have; the heart, keeping the earlier
// time; and the favorite recordings and albums that go by its URI, a
// recording taking the album id of the new file too. Two old URIs can go
// into one. Each move is in the journal, which loses what's older than
// the listens it keeps. How many moved
fn apply_moves(tx: &rusqlite::Transaction, moves: &[UriMove], now: i64) -> rusqlite::Result<usize> {
    // Each statement is made once for the run, which can move thousands
    let exec = |sql: &str, params: &[&dyn rusqlite::ToSql]| tx.prepare_cached(sql)?.execute(params);
    let run: i64 = tx.query_row(
        "SELECT COALESCE(MAX(run), 0) + 1 FROM uri_moves",
        [],
        |row| row.get(0),
    )?;
    // The listens, in one pass, as nothing finds them by URI faster
    // Each old URI comes once, as `stat_uris()` gives each once: twice, its
    // listens would go with one move and its totals with another
    debug_assert_eq!(
        moves
            .iter()
            .map(|moved| moved.old.as_str())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        moves.len()
    );
    let old: HashMap<&str, usize> = moves
        .iter()
        .enumerate()
        .map(|(i, moved)| (moved.old.as_str(), i))
        .collect();
    let mut rows: Vec<Vec<i64>> = vec![Vec::new(); moves.len()];
    {
        let mut stmt = tx.prepare("SELECT rowid, uri FROM listens")?;
        let mut listens = stmt.query([])?;
        while let Some(listen) = listens.next()? {
            let uri: String = listen.get(1)?;
            if let Some(&i) = old.get(uri.as_str()) {
                rows[i].push(listen.get(0)?);
            }
        }
    }
    let mut moved_count = 0;
    for (moved, rows) in moves.iter().zip(rows) {
        let (from, to) = (moved.old.as_str(), moved.new.as_str());
        if from == to {
            continue;
        }
        let before = side(tx, from)?;
        let after = side(tx, to)?;
        let recordings: i64 = tx
            .prepare_cached("SELECT COUNT(*) FROM favorite_recordings WHERE uri = ?1")?
            .query_row([from], |row| row.get(0))?;
        let albums: i64 = tx
            .prepare_cached("SELECT COUNT(*) FROM favorite_albums WHERE uri = ?1")?
            .query_row([from], |row| row.get(0))?;
        if before == Side::default() && rows.is_empty() && recordings == 0 && albums == 0 {
            continue;
        }
        for row in &rows {
            exec(
                "UPDATE listens SET uri = ?2 WHERE rowid = ?1",
                params![row, to],
            )?;
        }
        match (before.totals, after.totals) {
            (Some([plays, heard, last]), Some(_)) => {
                exec(
                    "UPDATE totals SET plays = plays + ?2, heard = heard + ?3,
                         last_played = MAX(last_played, ?4)
                     WHERE uri = ?1",
                    params![to, plays, heard, last],
                )?;
                exec("DELETE FROM totals WHERE uri = ?1", params![from])?;
            }
            (Some(_), None) => {
                exec(
                    "UPDATE totals SET uri = ?2 WHERE uri = ?1",
                    params![from, to],
                )?;
            }
            (None, _) => (),
        }
        match (before.favorited, after.favorited) {
            (Some(added), Some(_)) => {
                exec(
                    "UPDATE favorites SET added = MIN(added, ?2) WHERE uri = ?1",
                    params![to, added],
                )?;
                exec("DELETE FROM favorites WHERE uri = ?1", params![from])?;
            }
            (Some(_), None) => {
                exec(
                    "UPDATE favorites SET uri = ?2 WHERE uri = ?1",
                    params![from, to],
                )?;
            }
            (None, _) => (),
        }
        // A recording kept already at the new URI stays as it is
        exec(
            "UPDATE OR IGNORE favorite_recordings SET uri = ?2, album_id = COALESCE(?3, album_id)
             WHERE uri = ?1",
            params![from, to, moved.album_id],
        )?;
        exec(
            "DELETE FROM favorite_recordings WHERE uri = ?1",
            params![from],
        )?;
        exec(
            "UPDATE favorite_albums SET uri = ?2 WHERE uri = ?1",
            params![from, to],
        )?;
        let listen_rows = rows
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let part = |side: Side, i: usize| side.totals.map(|totals| totals[i]);
        exec(
            "INSERT INTO uri_moves (run, moved, old_uri, new_uri,
                 old_plays, old_heard, old_last_played, old_favorited,
                 new_plays, new_heard, new_last_played, new_favorited,
                 listen_rows, recordings, albums)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            params![
                run,
                now,
                from,
                to,
                part(before, 0),
                part(before, 1),
                part(before, 2),
                before.favorited,
                part(after, 0),
                part(after, 1),
                part(after, 2),
                after.favorited,
                listen_rows,
                recordings,
                albums
            ],
        )?;
        moved_count += 1;
    }
    // As the log does, by its own time, see `kept_from()`. Runs are seldom
    // less than a week apart, so it keeps about the last 52 runs, which can
    // be years of them
    if moved_count > 0
        && let Err(e) = prune(
            tx,
            "SELECT DISTINCT moved FROM uri_moves WHERE moved <= ?1 ORDER BY moved DESC",
            "DELETE FROM uri_moves WHERE moved < ?1",
            now,
        )
    {
        warn!("Unable to drop the oldest moves of the journal: {e}");
    }
    Ok(moved_count)
}

// The copies and the files SQLite keeps beside one, which Clear the Play
// History removes, see `clear_history()`
pub(super) fn copy_files(dir: &Path) -> Vec<PathBuf> {
    [COPY, LARGE_COPY]
        .iter()
        .flat_map(|name| {
            ["", ".tmp", "-wal", "-shm", ".tmp-wal", ".tmp-shm"]
                .iter()
                .map(move |end| dir.join(format!("{name}{end}")))
        })
        .collect()
}

// Puts back what a run of moves changed in the listens, the totals and the
// favorite tracks, by the journal, which proves it has what it takes; the
// favorite recordings and albums are only counted there
#[cfg(test)]
pub(super) fn take_back(conn: &mut Connection, run: i64) -> rusqlite::Result<()> {
    type Row = (String, String, [Option<i64>; 4], [Option<i64>; 4], String);
    let tx = conn.transaction()?;
    let rows: Vec<Row> = {
        let mut stmt = tx.prepare(
            "SELECT old_uri, new_uri, old_plays, old_heard, old_last_played, old_favorited,
                    new_plays, new_heard, new_last_played, new_favorited, listen_rows
             FROM uri_moves WHERE run = ?1 ORDER BY rowid DESC",
        )?;
        stmt.query_map([run], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                [row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?],
                [row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?],
                row.get(10)?,
            ))
        })?
        .collect::<rusqlite::Result<_>>()?
    };
    let restore = |uri: &str, side: [Option<i64>; 4]| -> rusqlite::Result<()> {
        tx.execute("DELETE FROM totals WHERE uri = ?1", [uri])?;
        if let [Some(plays), Some(heard), Some(last), _] = side {
            tx.execute(
                "INSERT INTO totals (uri, plays, heard, last_played) VALUES (?1, ?2, ?3, ?4)",
                params![uri, plays, heard, last],
            )?;
        }
        tx.execute("DELETE FROM favorites WHERE uri = ?1", [uri])?;
        if let Some(added) = side[3] {
            tx.execute(
                "INSERT INTO favorites (uri, added) VALUES (?1, ?2)",
                params![uri, added],
            )?;
        }
        Ok(())
    };
    for (old, new, before, after, listen_rows) in rows {
        for row in listen_rows.split(',').filter(|row| !row.is_empty()) {
            tx.execute(
                "UPDATE listens SET uri = ?2 WHERE rowid = ?1",
                params![row, old],
            )?;
        }
        restore(&old, before)?;
        restore(&new, after)?;
    }
    tx.execute("DELETE FROM uri_moves WHERE run = ?1", [run])?;
    tx.commit()
}

#[cfg(test)]
mod tests;
