// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! Carrying out a smart playlist's rule: the library's tracks that its
//! terms match, taken in units (`by:`), the units picked for the limit in
//! the order of `pick:`, and played in the order of `sort:`. Each of the two
//! goes by the other when it's left out, and by the order of the albums
//! when both are, see `search_query::Directives` for what each one means.
//! The play stats are read once, and the relative dates go by one time, for
//! matching and for sorting alike, so that the two agree

use rand::{Rng, seq::SliceRandom};

use super::*;
use crate::{
    audio::{
        Flag, SortKey as QueueSort, shuffle,
        sort::{self, Rank, SortUnits},
    },
    search_query::{self, Directives, Field, Kind, Limit, Per, PerKey, SortBy, SortKey, Unit},
};

// How many units `RuleTracks` names, for the editor to show what a rule
// finds
const NAMED_UNITS: usize = 3;

// What a rule gives, see `rule_tracks()`
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct RuleTracks {
    // In the order they play
    pub(crate) paths: Vec<PathBuf>,
    // How many units it gives, see `Unit`, and how many units it matched,
    // before the limit
    pub(crate) units: usize,
    pub(crate) matched_units: usize,
    // How many of each are recordings of works, under `by:work` and
    // `by:whole-work`, whose other units are tracks that aren't part of a
    // work; none under the other units
    pub(crate) works: usize,
    pub(crate) matched_works: usize,
    // The names of the first units it gives, in the order they play, up to
    // `NAMED_UNITS`: an album's, a work's, or a track's title
    pub(crate) names: Vec<String>,
    // How long the tracks it gives are, in seconds, as the limit counts
    // them, see `unit_lengths()`
    pub(crate) length: u64,
    // The id of the library and the last arrival number it had given when
    // the tracks were read, see `seen`: a file of the library numbered past
    // it came in since. In the middle of a scan, the number it had when the
    // scan started, see `seen::settled_arrival()`. The numbers are on the
    // files, so the tracks of a CUE sheet go by the sheet's
    pub(crate) library_id: String,
    pub(crate) last_arrival: i64,
}

// Which tracks a rule is carried out over
#[derive(Clone, Copy)]
enum Among<'a> {
    // All the library's
    All,
    // Those of the files that came into the library numbered past `after`,
    // and up to `up_to` if it's given, when it's the library of
    // `library_id`, and short of those of the music folders that are `away`,
    // see `rule_arrivals()`
    ArrivedAfter {
        library_id: &'a str,
        after: i64,
        up_to: Option<i64>,
        away: &'a [PathBuf],
    },
    // All the library's, but the units with what the queue has
    Lacking(Lacked<'a>),
}

// What a queue has, whose units a rule leaves out, see
// `rule_tracks_lacking()`: the files of its tracks, and the URIs plays.db
// keeps something by, whose files can have been renamed since
#[derive(Clone, Copy)]
struct Lacked<'a> {
    had: &'a HashSet<PathBuf>,
    stat_uris: &'a [String],
}

// The tracks a rule gives now, with `sources` for what its search needs
// from the window; the tracks in the `hidden` folders are left out. None
// when the library can't be read, or when `stop` is set, from another
// thread, while they're read, which stops reading them. Putting them in
// order, once they're read, runs to its end, as it takes less time than
// reading them. This blocks
pub(crate) fn rule_tracks(
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    stop: Option<&Arc<AtomicBool>>,
) -> Option<RuleTracks> {
    let read = |conn: &mut Connection| {
        query_rule_tracks(
            conn,
            query,
            sources,
            hidden,
            Context::now(),
            &mut rand::rng(),
        )
    };
    with_connection(|conn| match stop {
        Some(stop) => stoppable(conn, stop, read),
        None => read(conn),
    })
    .inspect_err(|e| {
        if e.sqlite_error_code() != Some(rusqlite::ErrorCode::OperationInterrupted) {
            warn!("Unable to find the tracks of a smart playlist: {e}");
        }
    })
    .ok()
}

pub(super) fn query_rule_tracks<R: Rng + ?Sized>(
    conn: &mut Connection,
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    context: Context,
    rng: &mut R,
) -> rusqlite::Result<RuleTracks> {
    let run = RuleRun {
        query,
        sources,
        hidden,
        among: Among::All,
        context,
    };
    carry_out(conn, run, rng, Units::select)
}

// The tracks a rule gives without the units that have one of `had`: what
// the queue that an endless smart playlist plays in takes as it's about to
// end, see `Window::top_up_queue()`, also those with the new path of a
// file of `had` that was renamed, see `seen::renamed_paths()`, and, in the
// middle of a scan, those it's still writing, see `unsettled_tracks()`. The
// units are left out before they're picked and limited, as the limit would
// give the same ones again. A rule that reads plays.db also leaves out the
// files renamed since their play stats and favorites last followed them,
// see `play_stats::move_tracks()`, which are still at their old URIs: it
// can be carried out in the middle of a scan or of the renames, and would
// take such a file for one never played. Their URIs are read before the
// stats the rule goes by, so that a move made in between leaves out more,
// rather than less. None when the library can't be read. This blocks
pub(crate) fn rule_tracks_lacking(
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    had: &HashSet<PathBuf>,
) -> Option<RuleTracks> {
    let needs = query.rule_needs();
    let stat_uris = if needs.any_plays() || needs.any_favorites() {
        crate::play_stats::stat_uris()
    } else {
        Vec::new()
    };
    let lacked = Lacked {
        had,
        stat_uris: &stat_uris,
    };
    with_connection(|conn| {
        query_rule_tracks_lacking(
            conn,
            query,
            sources,
            hidden,
            lacked,
            Context::now(),
            &mut rand::rng(),
        )
    })
    .inspect_err(|e| warn!("Unable to find more tracks of a smart playlist: {e}"))
    .ok()
}

fn query_rule_tracks_lacking<R: Rng + ?Sized>(
    conn: &mut Connection,
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    lacked: Lacked,
    context: Context,
    rng: &mut R,
) -> rusqlite::Result<RuleTracks> {
    let run = RuleRun {
        query,
        sources,
        hidden,
        among: Among::Lacking(lacked),
        context,
    };
    carry_out(conn, run, rng, Units::select)
}

// What a rule gives among the tracks that came into the library since a
// queue that follows it took the last of them in, see `rule_arrivals()`
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Arrivals {
    // In the rule's order among themselves
    pub(crate) paths: Vec<PathBuf>,
    // As in `RuleTracks`: the library's id and its last arrival number,
    // which the queue's become
    pub(crate) library_id: String,
    pub(crate) last_arrival: i64,
}

// The tracks a rule gives among those of the files that came into the
// library numbered past `after`, see `seen`, in the rule's order among
// themselves, for a queue that follows a smart playlist and has taken in
// the files up to that number; with `up_to`, only those numbered up to it,
// for the tracks that wait to be added. In the middle of a scan, only those
// numbered before it, as the number given is the one from before it, see
// `seen::settled_arrival()`. A unit gives only its tracks that came in,
// but they come in as part of a unit the rule gives, so a new track of an
// album that `by:whole-album` gives comes in even if it doesn't match
// itself. Nothing comes in from a library other than that of `library_id`,
// such as one made again, nor from one whose numbers are behind `after`,
// such as one put back from a backup, as their numbers don't go with the
// queue's; nor for a rule with a limit, as a newcomer would have to push
// another track out. The `hidden` folders' tracks are left out, and while a
// music folder among them is `away`, as a drive that isn't plugged in, the
// tracks come in only up to the first number of a file there, or of a
// change there, which is the number given back: what's past it waits until
// the folder is back, or is no longer a music folder. The tracks of a
// folder that's away can't come in, and if the number went past them, they
// never would, while the tracks taken past them would come back after the
// user removed them. None when the library can't be read. This blocks
pub(crate) fn rule_arrivals(
    query: &Query,
    sources: Option<&SearchSources>,
    (hidden, away): (&[PathBuf], &[PathBuf]),
    library_id: &str,
    after: i64,
    up_to: Option<i64>,
) -> Option<Arrivals> {
    with_connection(|conn| {
        let among = Among::ArrivedAfter {
            library_id,
            after,
            up_to,
            away,
        };
        query_rule_arrivals(
            conn,
            RuleRun {
                query,
                sources,
                hidden,
                among,
                context: Context::now(),
            },
            &mut rand::rng(),
        )
    })
    .inspect_err(|e| warn!("Unable to find the new tracks of a smart playlist: {e}"))
    .ok()
}

fn query_rule_arrivals<R: Rng + ?Sized>(
    conn: &mut Connection,
    run: RuleRun,
    rng: &mut R,
) -> rusqlite::Result<Arrivals> {
    // A rule without a limit gives every unit it finds
    let tracks = carry_out(conn, run, rng, |_, _, _| Selection::All)?;
    Ok(Arrivals {
        paths: tracks.paths,
        library_id: tracks.library_id,
        last_arrival: tracks.last_arrival,
    })
}

// The random order a rule plays its tracks in, when that's all its order
// is: `shuffle` or `random`, alone, in `sort:`, or in `pick:` when `sort:` is
// left out. A queue that keeps that order mixes the new tracks in, see
// `shuffle::mixed_in_order()`
pub(crate) fn random_order(query: &Query) -> Option<SortBy> {
    match pick_and_sort(query.directives()) {
        (_, [key]) if key.by.is_random() => Some(key.by),
        _ => None,
    }
}

// A rule to carry out, with what it reads, see `read_rule()`
#[derive(Clone, Copy)]
struct RuleRun<'a> {
    query: &'a Query,
    sources: Option<&'a SearchSources>,
    hidden: &'a [PathBuf],
    among: Among<'a>,
    context: Context,
}

// The tracks a rule gives when the first tracks of all the units it finds
// are read, which `Units::select()` leaves out where they can't change what
// it gives: for the tests, which check that they don't
#[cfg(test)]
pub(super) fn query_rule_tracks_among_all<R: Rng + ?Sized>(
    conn: &mut Connection,
    query: &Query,
    context: Context,
    rng: &mut R,
) -> rusqlite::Result<RuleTracks> {
    let run = RuleRun {
        query,
        sources: None,
        hidden: &[],
        among: Among::All,
        context,
    };
    carry_out(conn, run, rng, |_, _, _| Selection::All)
}

// Carries out a rule, with `select` for the units whose first tracks are
// read, see `Units::select()`
fn carry_out<R: Rng + ?Sized>(
    conn: &mut Connection,
    run: RuleRun,
    rng: &mut R,
    select: impl FnOnce(&Units, &Directives, &mut R) -> Selection,
) -> rusqlite::Result<RuleTracks> {
    // One read, so that the tracks go with the last arrival number: a
    // chunk of the scan committed between the two would move the number
    // past files that aren't among the tracks. In the middle of a scan, the
    // number is the one from before it, see `seen::settled_arrival()`,
    // which is read first. It ends before the units are put in order by
    // their first tracks, which takes a while for many, as a read holds up
    // the scan's writes where the database can't keep its log (WAL); before
    // it ends, they're only told apart by what's known of them without
    // those
    let settled = seen::settled_arrival(conn)?;
    let tx = conn.transaction()?;
    let mut units = read_rule(&tx, run, &settled)?;
    let directives = run.query.directives();
    let selection = select(&units, directives, rng);
    units.keep(selection);
    let first_paths: Vec<&Path> = units
        .found
        .iter()
        .map(|unit| unit.paths[0].as_path())
        .collect();
    units.firsts = read_firsts(&tx, &first_paths, reads_fields(directives))?;
    tx.commit()?;
    Ok(units.into_tracks(directives, rng))
}

// What carrying out a rule reads from the library, through `conn`, which
// a transaction holds, so that it's all of one moment, but the first
// tracks of the units, see `First`. Among the tracks that came in, see
// `rule_arrivals()`, only the units with one of them are kept, before
// they're put in order: a rule a queue follows has no limit, and would
// otherwise put the whole library in order after each scan. `settled` is
// the library's id and the last arrival number that no scan is in the
// middle of giving, see `seen::settled_arrival()`: the last number is that
// one, and the tracks that came in are those numbered up to it, so that
// the files a scan is numbering, half of an album among them, come in once
// it's over, and aren't past the number the queue then has
fn read_rule(
    conn: &Connection,
    run: RuleRun,
    (settled_id, settled): &(String, i64),
) -> rusqlite::Result<Units> {
    let RuleRun {
        query,
        sources,
        hidden,
        among,
        context,
    } = run;
    let (library_id, last_arrival) = seen::last_arrival(conn)?;
    let last_arrival = if library_id == *settled_id {
        last_arrival.min(*settled)
    } else {
        last_arrival
    };
    // The numbers the files that came in and changed go by, see
    // `with_changed()`
    let mut numbers = None;
    // The number given back when a folder that's away stops the tracks
    // that come in, see `rule_arrivals()`
    let mut stopped = None;
    let arriving = match among {
        Among::All | Among::Lacking(_) => None,
        // Nothing came in, or the numbers aren't the queue's
        Among::ArrivedAfter {
            library_id: kept,
            after,
            ..
        } if kept != library_id || after >= last_arrival || query.directives().is_limited() => {
            Some(HashSet::new())
        }
        Among::ArrivedAfter {
            after, up_to, away, ..
        } => {
            let mut up_to = up_to.map_or(last_arrival, |up_to| up_to.min(last_arrival));
            if let Some(owed) = first_owed(conn, away, after, up_to)? {
                up_to = owed - 1;
                stopped = Some(up_to);
            }
            numbers = Some((after, up_to));
            Some(arriving_tracks(conn, after, up_to)?)
        }
    };
    let changed = match numbers {
        Some((after, up_to)) => conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM changed_tracks WHERE number > ?1 AND number <= ?2)",
            [after, up_to],
            |row| row.get(0),
        )?,
        None => false,
    };
    // It finds nothing: the play stats aren't read, as the queue that
    // follows a rule looks for new tracks after every scan
    let finds_nothing = query.has_errors()
        || arriving
            .as_ref()
            .is_some_and(|arriving| arriving.is_empty() && !changed);
    let needs = query.rule_needs();
    let stats = if finds_nothing {
        Arc::default()
    } else {
        search_stats(&needs)
    };
    // A favorite work makes those that are one with it on the Works page
    // favorites, as its heart shows them, read in the snapshot of the
    // tracks: the statements of the rule then agree with the units, which
    // `listed_works()` makes from the same groups. When it finds nothing,
    // `stats` are empty, and so are they
    let favorite_works = widened_favorite_works(conn, hidden, &needs, &stats)?;
    let reading = Reading {
        context,
        stats,
        favorite_works,
    };
    let mut units = Units {
        found: Vec::new(),
        firsts: Vec::new(),
        dates: Vec::new(),
        lengths: Vec::new(),
        matched_units: 0,
        matched_works: 0,
        picked: false,
        stats: Arc::clone(&reading.stats),
        now: context.now,
        library_id,
        last_arrival: stopped.unwrap_or(last_arrival),
        arriving: None,
    };
    if finds_nothing {
        return Ok(units);
    }

    let filter = TrackFilter {
        query: (!query.matches_all()).then(|| Arc::new(query.clone())),
        sources: Some(Arc::new(SearchSources {
            reading: Some(reading),
            ..sources.cloned().unwrap_or_default()
        })),
        ..Default::default()
    };
    let directives = query.directives();
    let mut paths = unit_paths(conn, &filter, directives.by, hidden)?;
    // `per:work` counts a track's work as the one the Works page lists it
    // under, as the units of `by:work` are. Read without the hidden
    // folders, as the page has them, in this read of the tracks
    if directives.per.is_some_and(|per| per.key == PerKey::Work)
        && !matches!(directives.by, Unit::Work | Unit::WholeWork)
    {
        let listings = query_work_listings(conn, hidden)?;
        for key in paths.iter_mut().filter_map(|unit| unit.work_key.as_mut()) {
            let head = listings.head(key);
            if head != key {
                *key = head.to_owned();
            }
        }
    }
    let arriving = match (arriving, numbers) {
        (Some(new), Some(numbers)) if changed => Some(with_changed(
            conn,
            &filter,
            new,
            numbers,
            &paths,
            directives.by,
            hidden,
        )?),
        (arriving, _) => arriving,
    };
    if let Some(arriving) = &arriving {
        paths.retain(|unit| unit.paths.iter().any(|path| arriving.contains(path)));
    }
    if let Among::Lacking(Lacked { had, stat_uris }) = among {
        paths.retain(|unit| !unit.paths.iter().any(|path| had.contains(path)));
        // Nor, in the middle of a scan, those with a track it has written,
        // whose other tracks can be in a chunk it hasn't written yet: once
        // the queue has a part, the unit is one it has, and an endless
        // smart playlist takes in no new tracks, so the rest would never
        // come. They're picked once the scan is over. Not the units that
        // are one track, which are whole
        let may_grow = |unit: &UnitPaths| match directives.by {
            Unit::Track => false,
            // The others are the tracks that aren't part of a work
            Unit::Work | Unit::WholeWork => unit.work,
            Unit::Album | Unit::WholeAlbum => true,
        };
        if paths.iter().any(may_grow) {
            let unsettled = unsettled_tracks(conn, last_arrival)?;
            if !unsettled.is_empty() {
                paths.retain(|unit| {
                    !may_grow(unit) || !unit.paths.iter().any(|path| unsettled.contains(path))
                });
            }
        }
        // Nor those with a file of the queue under the new path it was
        // renamed to, which the queue has under its old one until the
        // renames are followed, and would have twice then: a scan writes
        // the files as it reads them, so the library can have one before.
        // Nor those with a file whose stats are still at the URI it was
        // renamed from, see `rule_tracks_lacking()`. Looked up in the same
        // read as the units, so that a file the scan wrote since is among
        // neither. All the URIs are looked up, not only those that aren't
        // the library's tracks, as `stat_lookups()` takes after a scan:
        // the scan deletes the rows of the files that are gone in its last
        // transaction, so in the middle of one, a renamed file's old path
        // is still one of the library's tracks
        if !paths.is_empty() {
            let had: Vec<PathBuf> = had.iter().cloned().collect();
            let mut renamed = seen::renamed_paths(conn, &had)?;
            let stat_paths: Vec<PathBuf> = stat_uris
                .iter()
                .filter(|uri| uri.starts_with("file:"))
                .filter_map(|uri| gio::File::for_uri(uri).path())
                .collect();
            if !stat_paths.is_empty() {
                renamed.extend(seen::renamed_paths(conn, &stat_paths)?);
            }
            if !renamed.is_empty() {
                paths.retain(|unit| !unit.paths.iter().any(|path| renamed.contains(path)));
            }
        }
    }
    units.arriving = arriving;
    units.found = found_units(paths, &units.stats);
    units.matched_units = units.found.len();
    units.matched_works = units.found.iter().filter(|unit| unit.work).count();
    let reads_dates = directives
        .keys()
        .any(|key| matches!(key.by, SortBy::Date(_) | SortBy::Artist));
    units.dates = if reads_dates {
        let albums = dates_by_album(conn, hidden)?;
        units
            .found
            .iter()
            .map(|unit| albums.get(&unit.album_id).copied().unwrap_or_default())
            .collect()
    } else {
        vec![SortDates::default(); units.found.len()]
    };
    units.lengths = unit_lengths(&units.found);
    Ok(units)
}

// The tracks of the files that came into the library numbered past
// `after` and up to `up_to`, see `seen`. The numbers are on the files, and
// the path of a track of a CUE sheet is under its sheet, so they're found
// through the files the tracks come from. The rule's tracks are kept to
// them in Rust, as a statement takes a limited number of values. A file
// that came in with tags that couldn't be read yet waits with a number
// below them all, see `seen::WAITING`
fn arriving_tracks(
    conn: &Connection,
    after: i64,
    up_to: i64,
) -> rusqlite::Result<HashSet<PathBuf>> {
    let mut stmt = conn.prepare(
        "SELECT t.path FROM seen_files s JOIN tracks t ON t.file = s.path
         WHERE s.arrival > MAX(?1, 0) AND s.arrival <= ?2",
    )?;
    stmt.query_map([after, up_to], |row| Ok(path_from_bytes(row.get(0)?)))?
        .collect()
}

// The first number past `after` and up to `up_to` that a file with tracks
// in one of the music folders that are `away` came in with, or that a
// track there changed with, see `rule_arrivals()`. The tracks of a folder
// that's away stay in the library, hidden, until it's back
fn first_owed(
    conn: &Connection,
    away: &[PathBuf],
    after: i64,
    up_to: i64,
) -> rusqlite::Result<Option<i64>> {
    let mut first: Option<i64> = None;
    for folder in away {
        let (start, end) = folder_range(folder);
        let owed: Option<i64> = conn.query_row(
            "SELECT MIN(number) FROM (
                 SELECT MIN(s.arrival) AS number FROM seen_files s
                 WHERE s.path >= ?3 AND s.path < ?4
                   AND s.arrival > MAX(?1, 0) AND s.arrival <= ?2
                   AND EXISTS (SELECT 1 FROM tracks t WHERE t.file = s.path)
                 UNION ALL
                 SELECT MIN(number) FROM changed_tracks
                 WHERE path >= ?3 AND path < ?4 AND number > ?1 AND number <= ?2
             )",
            rusqlite::params![after, up_to, start, end],
            |row| row.get(0),
        )?;
        first = match (first, owed) {
            (Some(first), Some(owed)) => Some(first.min(owed)),
            (first, owed) => first.or(owed),
        };
    }
    Ok(first)
}

// The tracks that a scan in the middle of its chunks has written, as the
// read through `conn` tells them: those of the files it numbered past
// `settled`, the last number that no scan is in the middle of giving, see
// `seen::settled_arrival()`, and those of the files it read again after a
// new version of the schema dropped their tracks, whose added times wait
// in `added_times` until its last transaction, see `keep_added_times()`.
// Not those of the files it read again as they changed, which nothing
// tells apart; their albums are only split when a chunk's end falls in
// one whose id changed. Both are empty once the scan is over
fn unsettled_tracks(conn: &Connection, settled: i64) -> rusqlite::Result<HashSet<PathBuf>> {
    let mut tracks = arriving_tracks(conn, settled, i64::MAX)?;
    let mut stmt =
        conn.prepare("SELECT t.path FROM added_times a JOIN tracks t ON t.file = a.file")?;
    for path in stmt.query_map([], |row| Ok(path_from_bytes(row.get(0)?)))? {
        tracks.insert(path?);
    }
    Ok(tracks)
}

// The tracks that come in, `new` being those of the files that came in,
// with those of the files that changed numbered past the first of
// `numbers` and up to the second, see `changed_tracks`: a changed track
// comes in when the rule gives it now, and didn't before its first change
// past the first number, which is what the following last saw, by the
// path it had then, for a file renamed as it changed. A whole
// album or work, `by:whole-album` and `by:whole-work`, with a changed
// track comes in whole when none of its tracks was in it before: a track
// was when it matched before its first change, or when it didn't change
// and matches now. The changes past the second number count for what was
// in, as a scan in the middle of numbering them has written their tracks
// already, see `seen::settled_arrival()`, but not for what comes in, which
// they will once it's over; nor do the files numbered past it, which come
// in later, as do their units, by the same rule. A track joining a unit
// that the following has, as one tagged into an album that came in whole,
// doesn't come in, as the unit was in. A row of a file whose tags couldn't
// be read, which is in no album, never matched, as the rule takes no such
// track. What a row matched before goes by the play stats and the
// favorites of now, and by the works that are one now (`WorkListings`),
// for `is:favorite-work` on a row's work. `units` are those the rule gives
// now, with the tracks in the `hidden` folders left out
fn with_changed(
    conn: &Connection,
    filter: &TrackFilter,
    new: HashSet<PathBuf>,
    (after, up_to): (i64, i64),
    units: &[UnitPaths],
    by: Unit,
    hidden: &[PathBuf],
) -> rusqlite::Result<HashSet<PathBuf>> {
    use rusqlite::types::Value;

    // A track renamed as it changed is matched with the path it had then,
    // under the name the conditions read, but with the play stats and the
    // heart of its new one, which the stats of a renamed file move to: so
    // what it was and what it is read the same stats, whichever was read
    // after the move. Only the renamed rows: another file can be at the old
    // path since, whose rows read their own
    let mut renamed = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT old_path, path FROM changed_tracks WHERE number > ?1 AND old_path IS NOT NULL",
        )?;
        let mut rows = stmt.query([after])?;
        while let Some(row) = rows.next()? {
            renamed.insert(path_from_bytes(row.get(0)?), path_from_bytes(row.get(1)?));
        }
    }
    let renamed_filter = TrackFilter {
        sources: Some(Arc::new(SearchSources {
            stats_paths: renamed,
            ..filter.sources.as_deref().cloned().unwrap_or_default()
        })),
        ..filter.clone()
    };
    // Each track's first change, and whether it matched before it
    let mut before: HashMap<PathBuf, (i64, bool)> = HashMap::new();
    for (rows_filter, which) in [
        (filter, "old_path IS NULL"),
        (&renamed_filter, "old_path IS NOT NULL"),
    ] {
        let (conditions, mut values) = rows_filter.conditions(conn, hidden)?;
        values.push(Value::Integer(after).into());
        let mut stmt = conn.prepare(&format!(
            "SELECT new_path, number, CASE WHEN album_id IS NOT NULL{conditions} THEN 1 ELSE 0 END
             FROM (SELECT path AS new_path, coalesce(old_path, path) AS path, number, search,
                          fields, added, album_id, work_key
                   FROM changed_tracks WHERE number > ? AND {which})"
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
        while let Some(row) = rows.next()? {
            let change: (i64, bool) = (row.get(1)?, row.get::<_, i64>(2)? == 1);
            before
                .entry(path_from_bytes(row.get(0)?))
                .and_modify(|first| {
                    if change.0 < first.0 {
                        *first = change;
                    }
                })
                .or_insert(change);
        }
    }
    let in_window = |path: &PathBuf| before.get(path).is_some_and(|(number, _)| *number <= up_to);
    let mut arriving = new;
    match by {
        Unit::WholeAlbum | Unit::WholeWork => {
            let matching: HashSet<PathBuf> = unit_paths(conn, filter, Unit::Track, hidden)?
                .into_iter()
                .flat_map(|unit| unit.paths)
                .collect();
            // Those of the files that come in later, past `up_to`
            let later = arriving_tracks(conn, up_to, i64::MAX)?;
            // The tracks of new files, which come in by themselves, now or
            // later, whatever their changes since say: one edited after it
            // came in matched before the edit, but it doesn't make its unit
            // one that was in, nor does the edit make it one that changed
            let new = |path: &PathBuf| arriving.contains(path) || later.contains(path);
            let was_in = |unit: &UnitPaths| {
                unit.paths
                    .iter()
                    .filter(|path| !new(path))
                    .any(|path| match before.get(path) {
                        Some(&(_, matched)) => matched,
                        None => matching.contains(path),
                    })
            };
            let whole: Vec<PathBuf> = units
                .iter()
                .filter(|unit| unit.paths.iter().any(|path| !new(path) && in_window(path)))
                .filter(|unit| !was_in(unit))
                .flat_map(|unit| unit.paths.iter().filter(|path| !later.contains(*path)))
                .cloned()
                .collect();
            arriving.extend(whole);
        }
        Unit::Work | Unit::Album | Unit::Track => {
            let changed: Vec<PathBuf> = before
                .iter()
                .filter(|(_, (number, matched))| *number <= up_to && !matched)
                .map(|(path, _)| path.clone())
                .collect();
            arriving.extend(changed);
        }
    }
    Ok(arriving)
}

// The paths a rule gives on a library whose tracks are at `paths`, each on
// an album of its own, with `stats` as the play stats, at `now`, for the
// tests of the play stats
#[cfg(test)]
pub(crate) fn test_rule_paths(
    paths: &[PathBuf],
    stats: play_stats::SearchStats,
    rule: &str,
    now: i64,
) -> Vec<PathBuf> {
    tests::rule_paths_of(paths, stats, rule, now)
}

// A unit of tracks, see `Unit`, with its album and its tracks in their
// order
struct UnitPaths {
    album_id: String,
    paths: Vec<PathBuf>,
    // Whether it's a recording of a work, see `Found::work`
    work: bool,
    // See `Found`
    work_key: Option<String>,
    added: i64,
    known_lengths: Vec<u64>,
}

impl UnitPaths {
    fn new(album_id: String, work: bool, work_key: Option<String>) -> Self {
        Self {
            album_id,
            paths: Vec::new(),
            work,
            work_key,
            added: i64::MAX,
            known_lengths: Vec::new(),
        }
    }

    // Adds a track, with when it was added, and its length if it's known
    fn push(&mut self, path: PathBuf, added: i64, length: Option<u64>) {
        self.paths.push(path);
        self.added = self.added.min(added);
        self.known_lengths.extend(length);
    }
}

// The units of the tracks the filter matches, without the tracks in the
// `hidden` folders
fn unit_paths(
    conn: &Connection,
    filter: &TrackFilter,
    by: Unit,
    hidden: &[PathBuf],
) -> rusqlite::Result<Vec<UnitPaths>> {
    let alone = |tracks: Vec<TrackRow>| {
        tracks
            .into_iter()
            .map(|track| {
                let mut unit = UnitPaths::new(track.album_id, false, track.work_key);
                unit.push(track.path, track.added, track.length);
                unit
            })
            .collect::<Vec<_>>()
    };
    Ok(match by {
        Unit::Track => alone(track_rows(conn, filter, hidden, Tracks::Matching)?),
        Unit::Album => by_album(track_rows(conn, filter, hidden, Tracks::Matching)?),
        Unit::WholeAlbum => by_album(track_rows(conn, filter, hidden, Tracks::OfMatchingAlbums)?),
        Unit::Work | Unit::WholeWork => {
            // The recordings as the Works page counts them, which are
            // worked out over all the tracks of a work on an album
            let rows = query_work_rows(conn, filter, &[], hidden, Lengths::Read)?;
            let whole = by == Unit::WholeWork;
            let mut units: Vec<UnitPaths> = listed_works(&rows, &mut RecordingDates::new(conn))
                .into_iter()
                .flat_map(|work| {
                    let key = work.info.key;
                    work.recordings
                        .into_iter()
                        .map(move |recording| (key.clone(), recording))
                })
                .filter(|(_, recording)| recording.matching)
                .map(|(key, recording)| {
                    let rows: Vec<&WorkRow> = recording
                        .rows
                        .iter()
                        .map(|&i| &rows[i])
                        .filter(|row| whole || row.matching)
                        .collect();
                    let mut unit = UnitPaths::new(rows[0].album_id.clone(), true, Some(key));
                    for row in rows {
                        unit.push(row.path.clone(), row.added, row.length);
                    }
                    unit
                })
                .collect();
            // A track that isn't part of a work is a unit of its own
            units.extend(alone(track_rows(
                conn,
                filter,
                hidden,
                Tracks::MatchingWithoutWork,
            )?));
            units
        }
    })
}

// Which tracks `track_rows()` reads
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tracks {
    // Those the filter matches
    Matching,
    // Those it matches that aren't part of a work
    MatchingWithoutWork,
    // All those of the albums with a track it matches
    OfMatchingAlbums,
}

// A track that `track_rows()` reads, see `UnitPaths`
struct TrackRow {
    album_id: String,
    path: PathBuf,
    work_key: Option<String>,
    added: i64,
    length: Option<u64>,
    disc: Option<i64>,
    track: Option<i64>,
}

// Tracks of albums, each with its album, without the tracks in the
// `hidden` folders
fn track_rows(
    conn: &Connection,
    filter: &TrackFilter,
    hidden: &[PathBuf],
    tracks: Tracks,
) -> rusqlite::Result<Vec<TrackRow>> {
    use rusqlite::types::Value;

    let (hidden_sql, hidden_params) = hidden_condition("file", hidden);
    let conditions = filter.conditions_sql();
    let condition = match tracks {
        Tracks::Matching => conditions,
        Tracks::MatchingWithoutWork => format!(" AND work_key IS NULL{conditions}"),
        Tracks::OfMatchingAlbums => format!(
            " AND album_id IN (SELECT album_id FROM tracks
                               WHERE album_id IS NOT NULL{conditions}{hidden_sql})"
        ),
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT album_id, path, disc, track, added, dismas_length(fields), work_key FROM tracks
         WHERE album_id IS NOT NULL{condition}{hidden_sql}"
    ))?;
    let mut values = filter_values(conn, filter, hidden)?;
    if tracks == Tracks::OfMatchingAlbums {
        values.extend(
            hidden_params
                .into_iter()
                .map(|path| Value::Blob(path).into()),
        );
    }
    stmt.query_map(rusqlite::params_from_iter(values), |row| {
        Ok(TrackRow {
            album_id: row.get(0)?,
            path: path_from_bytes(row.get(1)?),
            disc: row.get(2)?,
            track: row.get(3)?,
            added: row.get(4)?,
            length: row
                .get::<_, Option<i64>>(5)?
                .and_then(|length| u64::try_from(length).ok()),
            work_key: row.get(6)?,
        })
    })?
    .collect()
}

// The tracks of each album together, in the order of their albums. Only
// the albums are put in order: the tracks taken one by one are put in the
// order of their albums when they tie by the keys of the rule, see
// `sort::ranked_order()`
fn by_album(tracks: Vec<TrackRow>) -> Vec<UnitPaths> {
    let mut tracks: Vec<(TrackOrder, TrackRow)> = tracks
        .into_iter()
        .map(|row| (TrackOrder::new(&row.path, row.disc, row.track), row))
        .collect();
    tracks.sort_by(|a, b| (&a.1.album_id, &a.0).cmp(&(&b.1.album_id, &b.0)));
    let mut albums: Vec<UnitPaths> = Vec::new();
    for (_, track) in tracks {
        match albums.last_mut() {
            Some(last) if last.album_id == track.album_id => {
                last.push(track.path, track.added, track.length);
            }
            _ => {
                let mut album = UnitPaths::new(track.album_id, false, track.work_key);
                album.push(track.path, track.added, track.length);
                albums.push(album);
            }
        }
    }
    albums
}

// A unit that a rule found, see `Unit`, with what it's picked and sorted by
// that's known without reading its first track, see `First`
#[derive(Default)]
struct Found {
    album_id: String,
    // Its tracks, in the order of their album
    paths: Vec<PathBuf>,
    // Whether it's a recording of a work, under `by:work` and
    // `by:whole-work`, rather than a track that isn't part of one
    work: bool,
    // The key of its work, as the library and the Works page have it, which
    // `per:work` counts it by: of the work it's a recording of, or else of
    // its first track's work, listed under the work the Works page lists it
    // under when `per:work` reads it, see `read_rule()`. None when that
    // track isn't part of a work
    work_key: Option<String>,
    // The earliest time one of its tracks was added, as the album grid
    // dates an album, and the lengths of its tracks that are known
    added: i64,
    known_lengths: Vec<u64>,
    // From the play stats: the plays of its most played track, and when one
    // of its tracks was last heard, and last marked a favorite
    plays: u32,
    played: Option<i64>,
    favorited: Option<i64>,
}

// The first track of a unit, as the units are picked and sorted by it
struct First {
    // Its entry, see `sort::Entry`, and its fields when a key reads them,
    // see `reads_fields()`: a unit goes by its first track's album, artist,
    // composers, title, file name, disc and track numbers and file's
    // properties, as in the queue's sort
    entry: SortEntry,
    fields: Option<String>,
    // The title its tags give, if any
    title: Option<String>,
}

impl First {
    // The artist the shuffle keeps from coming twice in a row, as for the
    // tracks of the queue, see `shuffle::artist()`. The entry's composers
    // are the names the queue's headers give, with the sort names the
    // library needs too, see `library::credited_work_composers()`
    fn shuffle_artist(&self) -> Option<String> {
        let movement = self.fields.as_deref().is_some_and(|fields| {
            field_values(fields, &[FieldCode::Is]).any(|flag| flag == Flag::Movement.name())
        });
        let composers = self.entry.composers.iter().map(|c| c.name.as_str());
        shuffle::artist(movement, composers, self.entry.artist.as_deref())
    }
}

// Whether a key of the directives reads the fields of the units' first
// tracks: the disc and track numbers and the file's properties are in
// them, and the shuffle tells movements apart by them
fn reads_fields(directives: &Directives) -> bool {
    directives.keys().any(|key| match key.by {
        SortBy::Shuffle => true,
        SortBy::Field(field) => field_number(field).is_some(),
        _ => false,
    })
}

// The codes of the fields of a field with numbers or dates whose value for
// a unit is its first track's, see `Units::value()`
fn field_number(field: Field) -> Option<&'static [FieldCode]> {
    match field.source() {
        search_query::Source::Tags(codes) if matches!(field.kind(), Kind::Number | Kind::Date) => {
            Some(codes)
        }
        _ => None,
    }
}

// What the units are picked and sorted by, see `Found`, with the play stats
// in `stats`
fn found_units(units: Vec<UnitPaths>, stats: &PathStats) -> Vec<Found> {
    units
        .into_iter()
        .map(
            |UnitPaths {
                 album_id,
                 paths,
                 work,
                 work_key,
                 added,
                 known_lengths,
             }| {
                let mut found = Found {
                    album_id,
                    work,
                    work_key,
                    added,
                    known_lengths,
                    plays: 0,
                    played: None,
                    favorited: None,
                    paths: Vec::new(),
                };
                for path in &paths {
                    if let Some(heard) = stats.heard.get(path) {
                        found.plays = found.plays.max(heard.plays);
                        found.played = found.played.max(Some(heard.last_heard));
                    }
                    if let Some(&marked) = stats.favorites.get(path) {
                        found.favorited = found.favorited.max(Some(marked));
                    }
                }
                found.paths = paths;
                found
            },
        )
        .collect()
}

// How many tracks `read_firsts()` reads in one query, well under the
// 32,766 values SQLite takes in one
const FIRSTS_PER_QUERY: usize = 500;

// The first tracks of units, at `paths`, in their order, with their fields
// if `with_fields`. They're read a few hundred in each query: a query for
// each one took a tenth of the time of a rule over 50,000 tracks one by
// one. Each track is in a single unit, so no path comes twice
fn read_firsts(
    conn: &Connection,
    paths: &[&Path],
    with_fields: bool,
) -> rusqlite::Result<Vec<First>> {
    let places: HashMap<&Path, usize> = paths.iter().zip(0..).map(|(&path, i)| (path, i)).collect();
    let mut firsts: Vec<Option<First>> =
        std::iter::repeat_with(|| None).take(paths.len()).collect();
    for chunk in paths.chunks(FIRSTS_PER_QUERY) {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {}, title, {} FROM tracks WHERE path IN ({})",
            if with_fields { "fields" } else { "NULL" },
            sort_entries::COLUMNS,
            placeholders(chunk.len()),
        ))?;
        let rows = stmt.query_map(
            rusqlite::params_from_iter(chunk.iter().map(|path| path_bytes(path))),
            |row| {
                Ok(First {
                    fields: row.get(0)?,
                    title: row.get(1)?,
                    entry: sort_entries::entry(row, 2)?,
                })
            },
        )?;
        for first in rows {
            let first = first?;
            if let Some(&i) = places.get(first.entry.path.as_path()) {
                firsts[i] = Some(first);
            }
        }
    }
    // As a query for one track gave no row
    firsts
        .into_iter()
        .map(|first| first.ok_or(rusqlite::Error::QueryReturnedNoRows))
        .collect()
}

// The dates of each album, by its id, as the album grid sorts it by them,
// see `query_albums()`, without the tracks in the `hidden` folders
fn dates_by_album(
    conn: &Connection,
    hidden: &[PathBuf],
) -> rusqlite::Result<HashMap<String, SortDates>> {
    let (hidden_sql, hidden_params) = hidden_condition("t.file", hidden);
    let mut stmt = conn.prepare(&format!(
        "SELECT t.album_id, {} FROM tracks t
         WHERE t.album_id IS NOT NULL{hidden_sql}
         GROUP BY t.album_id",
        album_dates_sql(),
    ))?;
    stmt.query_map(rusqlite::params_from_iter(hidden_params), |row| {
        Ok((row.get(0)?, album_dates(row, 1)?))
    })?
    .collect()
}

// How long each unit is, in whole seconds: a track whose length isn't
// known as long as its unit's others on average, and a unit with none
// known as long as the median unit; none when no unit's length is known
fn unit_lengths(found: &[Found]) -> Vec<Option<u64>> {
    let own: Vec<Option<u64>> = found
        .iter()
        .map(|unit| units_length(&unit.known_lengths, unit.paths.len()))
        .collect();
    let median = median_length(own.iter().flatten().copied());
    own.into_iter().map(|length| length.or(median)).collect()
}

// The units a rule can give, see `Units::select()`, by their places in
// `found`
enum Selection {
    // All of them
    All,
    // Those it picks among, in the order of `found`
    Among(Vec<usize>),
    // Those it picked, in the order of `pick:`, see `Units::directed()`
    Picked(Vec<usize>),
}

// The keys of `pick:` and of `sort:`, each going by the other when it's
// left out
fn pick_and_sort(directives: &Directives) -> (&[SortKey], &[SortKey]) {
    let pick = if directives.pick.is_empty() {
        &directives.sort
    } else {
        &directives.pick
    };
    let sort = if directives.sort.is_empty() {
        &directives.pick
    } else {
        &directives.sort
    };
    (pick, sort)
}

// The keys before a random order, and the random order, which only comes
// last
fn split_random(keys: &[SortKey]) -> (&[SortKey], Option<SortBy>) {
    match keys.split_last() {
        Some((last, before)) if last.by.is_random() => (before, Some(last.by)),
        _ => (keys, None),
    }
}

// Whether the units can be put in order by a key without their first
// tracks: by the play stats, when one was added, and their lengths, see
// `known_value()`
fn is_known(key: &SortKey) -> bool {
    match key.by {
        SortBy::Field(field) => known_value(&Found::default(), None, field).is_some(),
        SortBy::PlaysSince(_) => true,
        _ => false,
    }
}

// The value of a field for a unit, with `length` its length, when it's
// known without its first track; none for a field whose value is its first
// track's, see `Units::value()`
fn known_value(found: &Found, length: Option<u64>, field: Field) -> Option<Option<i64>> {
    let value = match field {
        Field::Plays => Some(i64::from(found.plays)),
        Field::Played => found.played,
        Field::Favorited => found.favorited,
        Field::Added => Some(found.added),
        Field::Length => length.and_then(|length| i64::try_from(length).ok()),
        _ => return None,
    };
    Some(value)
}

// The places of the units in the order of their `ranks`, each group of
// units that tie by them in the order `tied_order` gives it
fn tied_in_order(
    ranks: &[Vec<Rank>],
    count: usize,
    tied_order: impl FnMut(&[usize]) -> Vec<usize>,
) -> Vec<usize> {
    let mut order: Vec<usize> = (0..count).collect();
    tied_groups(ranks, &mut order)
        .flat_map(tied_order)
        .collect()
}

// Puts the places of the units in `order` in the order of their `ranks`,
// and gives the groups of those that tie by them
fn tied_groups<'a>(
    ranks: &'a [Vec<Rank>],
    order: &'a mut [usize],
) -> impl Iterator<Item = &'a [usize]> {
    order.sort_by(|&a, &b| sort::compare_ranks(ranks, a, b));
    let order: &'a [usize] = order;
    order.chunk_by(move |&a, &b| sort::compare_ranks(ranks, a, b).is_eq())
}

// The units that a limit can keep, in the order of their places, when
// they're picked in the order of their `ranks`, and the units that tie go
// in the order of their albums, which can't be known before their first
// tracks are read: the groups of units that tie, one after the other,
// until there are as many units as the limit says, the last group whole.
// For a length, while the length left is known, a group that fits whole,
// and a unit alone that fits; then the first group of units that doesn't
// fit whole, which the order of their albums decides, and after it, the
// units that fit in what was left before it, as no more can be left. A
// limit that keeps nothing keeps the first unit, so the first group is
// always kept. Exact, as a unit's ranks and album are each compared with
// another's alone, so that the order the units kept are put in is the order
// they have among all
fn candidates(ranks: &[Vec<Rank>], limit: Limit, lengths: &[Option<u64>]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    let groups = tied_groups(ranks, &mut order);
    let length = |unit: usize| lengths[unit].unwrap_or(0);
    let mut kept: Vec<usize> = Vec::new();
    match limit {
        Limit::Count(count) => {
            let count = usize::try_from(count).unwrap_or(usize::MAX);
            for group in groups {
                if kept.len() >= count {
                    break;
                }
                kept.extend_from_slice(group);
            }
        }
        Limit::Duration(seconds) => {
            let mut left = seconds;
            // The most that can be left, once what's left isn't known
            let mut at_most = None;
            for (i, group) in groups.enumerate() {
                if let Some(at_most) = at_most {
                    kept.extend(group.iter().filter(|&&unit| length(unit) <= at_most));
                    continue;
                }
                let total = group
                    .iter()
                    .map(|&unit| length(unit))
                    .fold(0, u64::saturating_add);
                if total <= left {
                    kept.extend_from_slice(group);
                    left -= total;
                } else if group.len() > 1 {
                    kept.extend_from_slice(group);
                    at_most = Some(left);
                } else if i == 0 {
                    kept.extend_from_slice(group);
                }
            }
        }
    }
    kept.sort_unstable();
    kept
}

// The units a rule found, with what they're picked and sorted by, see
// `read_rule()`
struct Units {
    found: Vec<Found>,
    // The first track of each unit
    firsts: Vec<First>,
    // The dates of the album of each unit, if a key reads them
    dates: Vec<SortDates>,
    // See `unit_lengths()`
    lengths: Vec<Option<u64>>,
    // How many units, and of them recordings of works, the rule matched, as
    // `keep()` leaves out those it can't give
    matched_units: usize,
    matched_works: usize,
    // Whether the units are those `pick:` and the limit keep, in their
    // order, see `Selection::Picked`
    picked: bool,
    stats: Arc<PathStats>,
    // For the shuffle, which goes by how long ago the tracks were heard
    now: i64,
    // See `RuleTracks`
    library_id: String,
    last_arrival: i64,
    // The tracks that came in, when the rule is carried out among them, see
    // `rule_arrivals()`: the units only give those
    arriving: Option<HashSet<PathBuf>>,
}

impl Units {
    // The units the directives can give, told apart only by what's known
    // of them without their first tracks, see `known_value()`, as reading
    // those and ranking by them takes most of the time when a rule finds
    // many units. With a limit, and a `pick:` that goes by what's known
    // alone, only the first tracks of the units it can keep are read: when
    // a random order follows the keys, those it picks, as the units that tie
    // by the keys then don't go in the order of their albums; and otherwise
    // those it can keep whichever way that order puts the units that tie,
    // see `candidates()`
    fn select<R: Rng + ?Sized>(&self, directives: &Directives, rng: &mut R) -> Selection {
        // `per:` goes by the first tracks of all the units
        let Some(limit) = directives.limit.filter(|_| directives.per.is_none()) else {
            return Selection::All;
        };
        let (pick, _) = pick_and_sort(directives);
        let (ranked, random) = split_random(pick);
        // The shuffle goes by the artists of the first tracks
        if !ranked.iter().all(is_known) || random == Some(SortBy::Shuffle) {
            return Selection::All;
        }
        let all: Vec<usize> = (0..self.found.len()).collect();
        let ranks: Vec<Vec<Rank>> = ranked
            .iter()
            .map(|key| self.value_ranks(&all, key.by, key.descending))
            .collect();
        // A plain random order, which reads no first track
        if let Some(random) = random {
            let order = tied_in_order(&ranks, all.len(), |tied| {
                self.random_order(tied.to_vec(), random, rng)
            });
            return Selection::Picked(limited(order, limit, &self.lengths));
        }
        Selection::Among(candidates(&ranks, limit, &self.lengths))
    }

    // Keeps only the units of the selection, in its order, before their
    // first tracks are read
    fn keep(&mut self, selection: Selection) {
        let (units, picked) = match selection {
            Selection::All => return,
            Selection::Among(units) => (units, false),
            Selection::Picked(units) => (units, true),
        };
        let mut found = std::mem::take(&mut self.found);
        self.found = units
            .iter()
            .map(|&unit| std::mem::take(&mut found[unit]))
            .collect();
        self.dates = units.iter().map(|&unit| self.dates[unit]).collect();
        self.lengths = units.iter().map(|&unit| self.lengths[unit]).collect();
        self.picked = picked;
    }

    // The tracks of the units the directives give, see `directed()`
    fn into_tracks(mut self, directives: &Directives, rng: &mut (impl Rng + ?Sized)) -> RuleTracks {
        let order = self.directed(directives, rng);
        let mut tracks = RuleTracks {
            units: order.len(),
            matched_units: self.matched_units,
            works: order.iter().filter(|&&unit| self.found[unit].work).count(),
            matched_works: self.matched_works,
            names: order
                .iter()
                .take(NAMED_UNITS)
                .map(|&unit| self.name(unit, directives.by).to_string())
                .collect(),
            length: order
                .iter()
                .map(|&unit| self.lengths[unit].unwrap_or(0))
                .sum(),
            library_id: std::mem::take(&mut self.library_id),
            last_arrival: self.last_arrival,
            paths: Vec::new(),
        };
        for unit in order {
            let paths = std::mem::take(&mut self.found[unit].paths);
            match &self.arriving {
                Some(arriving) => tracks
                    .paths
                    .extend(paths.into_iter().filter(|path| arriving.contains(path))),
                None => tracks.paths.extend(paths),
            }
        }
        tracks
    }

    // What the editor names a unit by, as the pages show it: an album's or
    // a work's name, or a track's title, or else its work or the title from
    // its file's name, see `sort::Entry::heading`
    fn name(&self, unit: usize, by: Unit) -> &str {
        let first = &self.firsts[unit];
        match by {
            Unit::Album | Unit::WholeAlbum => &first.entry.shown_album,
            Unit::Work | Unit::WholeWork if self.found[unit].work => &first.entry.work_name,
            _ => first.title.as_deref().unwrap_or(&first.entry.heading),
        }
    }

    // The units the directives give, in the order they play. `pick:` and
    // `sort:` each go by the other when it's left out
    fn directed(&self, directives: &Directives, rng: &mut (impl Rng + ?Sized)) -> Vec<usize> {
        let (pick, sort) = pick_and_sort(directives);
        let all: Vec<usize> = (0..self.found.len()).collect();
        if !directives.is_limited() {
            return self.order(&all, sort, rng);
        }
        let picked = if self.picked {
            all
        } else {
            let mut order = self.order(&all, pick, rng);
            if let Some(per) = directives.per {
                order = self.per_kept(order, per);
            }
            match directives.limit {
                Some(limit) => limited(order, limit, &self.lengths),
                None => order,
            }
        };
        // As they were picked, so that a random order isn't drawn again
        if sort == pick {
            return picked;
        }
        self.order(&picked, sort, rng)
    }

    // The units of `order`, in that order, but those past `per.count` of
    // each value of its key, see `per_value()`; a unit without one isn't
    // counted
    fn per_kept(&self, order: Vec<usize>, per: Per) -> Vec<usize> {
        let mut counts: HashMap<String, u32> = HashMap::new();
        order
            .into_iter()
            .filter(|&unit| {
                let Some(value) = self.per_value(unit, per.key) else {
                    return true;
                };
                let count = counts.entry(value).or_default();
                *count += 1;
                *count <= per.count
            })
            .collect()
    }

    // What `per:` counts a unit by: its first track's first artist, album
    // artist or composer, as the queue's sort tells them apart, and its
    // album or its work, as the library does
    fn per_value(&self, unit: usize, key: PerKey) -> Option<String> {
        let entry = &self.firsts[unit].entry;
        let name = |name: &Option<String>| {
            name.as_deref()
                .map(normalize_key_text)
                .filter(|name| !name.is_empty())
        };
        match key {
            PerKey::Artist => name(&entry.artist),
            PerKey::AlbumArtist => name(&entry.album_artist),
            PerKey::Composer => entry.composers.first().map(|composer| composer.key.clone()),
            PerKey::Album => Some(self.found[unit].album_id.clone()),
            PerKey::Work => self.found[unit].work_key.clone(),
        }
    }

    // The units `among` in the order of the `keys`. A random order, which
    // only comes last, orders the units that tie by the keys before it, and
    // otherwise they go by the order of their albums
    fn order(
        &self,
        among: &[usize],
        keys: &[SortKey],
        rng: &mut (impl Rng + ?Sized),
    ) -> Vec<usize> {
        let (ranked, random) = split_random(keys);
        let mut units =
            SortUnits::new(among.iter().map(|&unit| &self.firsts[unit].entry).collect());
        units.dates = among.iter().map(|&unit| self.dates[unit]).collect();
        let mut ranks: Vec<Vec<Rank>> = ranked
            .iter()
            .map(|key| self.ranks(among, &units, *key))
            .collect();
        // As in the queue's sort, either way
        if keys.last().is_some_and(|key| key.by == SortBy::Artist) {
            ranks.push(sort::recorded_after_artist(&units));
        }
        let Some(random) = random else {
            return sort::ranked_order(&units, &ranks)
                .into_iter()
                .map(|i| among[i])
                .collect();
        };
        tied_in_order(&ranks, among.len(), |tied| {
            let tied: Vec<usize> = tied.iter().map(|&i| among[i]).collect();
            self.random_order(tied, random, rng)
        })
    }

    // The ranks of the units `among` by a key, see `sort::Rank`, with
    // `units` for the queue's keys
    fn ranks(&self, among: &[usize], units: &SortUnits, key: SortKey) -> Vec<Rank> {
        let queue = |by| sort::key_ranks(by, key.descending, units);
        match key.by {
            SortBy::Album => queue(QueueSort::Album),
            SortBy::Artist => queue(QueueSort::Artist),
            SortBy::Composer => queue(QueueSort::Composer),
            SortBy::Title => queue(QueueSort::Title),
            SortBy::Date(kind) => queue(QueueSort::Date(kind)),
            SortBy::FileName => queue(QueueSort::FileName),
            SortBy::Field(_) | SortBy::PlaysSince(_) => {
                self.value_ranks(among, key.by, key.descending)
            }
            // Only last, and taken apart from the others, see `order()`
            SortBy::Random | SortBy::Shuffle => vec![Some(0); among.len()],
        }
    }

    // The ranks of the units `among` by a field, see `value()`, or by their
    // plays of a time back from now, see `plays_since()`
    fn value_ranks(&self, among: &[usize], by: SortBy, descending: bool) -> Vec<Rank> {
        let values: Vec<Option<i64>> = match by {
            SortBy::Field(field) => among.iter().map(|&unit| self.value(unit, field)).collect(),
            SortBy::PlaysSince(span) => {
                // Worked out once, as a month back takes the local time zone
                let since = span.since(self.now);
                among
                    .iter()
                    .map(|&unit| Some(self.plays_since(unit, since)))
                    .collect()
            }
            _ => vec![None; among.len()],
        };
        sort::ranks_by(&values, descending)
    }

    // The plays since `since` of the unit's most played track, as for
    // `plays`
    fn plays_since(&self, unit: usize, since: i64) -> i64 {
        self.found[unit]
            .paths
            .iter()
            .filter_map(|path| self.stats.listens.get(path))
            .map(|listens| search_query::plays_since(listens, since))
            .max()
            .unwrap_or(0)
    }

    // The value of a field with numbers for a unit, if it has one: for the
    // play stats, its most played track's plays, and the last time one of
    // its tracks was heard or marked; the earliest time one was added; its
    // length, see `known_value()`; and for the others, its first track's
    fn value(&self, unit: usize, field: Field) -> Option<i64> {
        if let Some(value) = known_value(&self.found[unit], self.lengths[unit], field) {
            return value;
        }
        let codes = field_number(field)?;
        let value = field_values(self.firsts[unit].fields.as_deref()?, codes).next()?;
        // A date by when it starts, as "1726/1731" by 1726
        match field.kind() {
            Kind::Date => search_query::tagged_span(value).map(|(start, _)| start),
            _ => value.parse().ok(),
        }
    }

    // The `tied` units in a random order: each as likely as another, or as
    // the queue's shuffle has them, by what was heard of them, with the same
    // artist kept from coming twice in a row
    fn random_order(
        &self,
        mut tied: Vec<usize>,
        random: SortBy,
        rng: &mut (impl Rng + ?Sized),
    ) -> Vec<usize> {
        if random != SortBy::Shuffle {
            tied.shuffle(rng);
            return tied;
        }
        // The shuffle moves the tracks of a unit together, as it moves the
        // movements of a work that continue it
        let mut units = Vec::new();
        let mut entries = Vec::new();
        for &unit in &tied {
            for (i, path) in self.found[unit].paths.iter().enumerate() {
                units.push(unit);
                entries.push(shuffle::Entry {
                    continues_work: i > 0,
                    artist: if i == 0 {
                        self.firsts[unit].shuffle_artist()
                    } else {
                        None
                    },
                    stats: self.stats.heard.get(path).copied(),
                });
            }
        }
        shuffle::shuffled_order(&entries, None, self.now, rng)
            .into_iter()
            .map(|track| units[track])
            .dedup()
            .collect()
    }
}

// The units a limit keeps of those in `order`, in that order: as many as it
// says, or those that fit in its length, one after the other, passing over
// a unit that doesn't fit in what's left. When none fits, the first alone,
// so that a limit never gives nothing. A unit whose length isn't known
// counts as nothing
fn limited(order: Vec<usize>, limit: Limit, lengths: &[Option<u64>]) -> Vec<usize> {
    match limit {
        Limit::Count(count) => order
            .into_iter()
            .take(usize::try_from(count).unwrap_or(usize::MAX))
            .collect(),
        Limit::Duration(seconds) => {
            let mut left = seconds;
            let kept: Vec<usize> = order
                .iter()
                .copied()
                .filter(|&unit| {
                    let length = lengths[unit].unwrap_or(0);
                    let fits = length <= left;
                    if fits {
                        left -= length;
                    }
                    fits
                })
                .collect();
            if kept.is_empty() {
                order.into_iter().take(1).collect()
            } else {
                kept
            }
        }
    }
}

#[cfg(test)]
mod tests;
