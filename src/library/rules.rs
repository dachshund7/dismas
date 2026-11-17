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
    search_query::{self, Directives, Field, Kind, Limit, SortBy, SortKey, Unit},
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
    // it came in since. The numbers are on the files, so the tracks of a CUE
    // sheet go by the sheet's
    #[allow(dead_code, reason = "the queue will take in new arrivals")]
    pub(crate) library_id: String,
    #[allow(dead_code, reason = "the queue will take in new arrivals")]
    pub(crate) last_arrival: i64,
}

// The tracks a rule gives now, with `sources` for what its search needs
// from the window; the tracks in the `hidden` folders are left out. None
// when the library can't be read. This blocks
pub(crate) fn rule_tracks(
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
) -> Option<RuleTracks> {
    with_connection(|conn| {
        query_rule_tracks(
            conn,
            query,
            sources,
            hidden,
            Context::now(),
            &mut rand::rng(),
        )
    })
    .inspect_err(|e| warn!("Unable to find the tracks of a smart playlist: {e}"))
    .ok()
}

pub(super) fn query_rule_tracks(
    conn: &mut Connection,
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    context: Context,
    rng: &mut (impl Rng + ?Sized),
) -> rusqlite::Result<RuleTracks> {
    // One read, so that the tracks go with the last arrival number: a
    // chunk of the scan committed between the two would move the number
    // past files that aren't among the tracks. It ends before the units
    // are put in order, which takes a while for many, as a read holds up
    // the scan's writes where the database can't keep its log (WAL)
    let tx = conn.transaction()?;
    let units = read_rule(&tx, query, sources, hidden, context)?;
    tx.commit()?;
    Ok(units.into_tracks(query.directives(), rng))
}

// What carrying out a rule reads from the library, through `conn`, which
// a transaction holds, so that it's all of one moment
fn read_rule(
    conn: &Connection,
    query: &Query,
    sources: Option<&SearchSources>,
    hidden: &[PathBuf],
    context: Context,
) -> rusqlite::Result<Units> {
    let (library_id, last_arrival) = conn.query_row(
        "SELECT library_id, last_arrival FROM library_state",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let reading = Reading {
        context,
        stats: search_stats(&query.rule_needs()),
    };
    let mut units = Units {
        found: Vec::new(),
        firsts: Vec::new(),
        dates: Vec::new(),
        lengths: Vec::new(),
        stats: Arc::clone(&reading.stats),
        now: context.now,
        library_id,
        last_arrival,
    };
    // It finds nothing
    if query.has_errors() {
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
    let paths = unit_paths(conn, &filter, directives.by, hidden)?;
    units.found = found_units(paths, &units.stats);
    let first_paths: Vec<&Path> = units
        .found
        .iter()
        .map(|unit| unit.paths[0].as_path())
        .collect();
    units.firsts = read_firsts(conn, &first_paths, reads_fields(directives))?;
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
    added: i64,
    known_lengths: Vec<u64>,
}

impl UnitPaths {
    fn new(album_id: String, work: bool) -> Self {
        Self {
            album_id,
            paths: Vec::new(),
            work,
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
                let mut unit = UnitPaths::new(track.album_id, false);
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
                .flat_map(|work| work.recordings)
                .filter(|recording| recording.matching)
                .map(|recording| {
                    let rows: Vec<&WorkRow> = recording
                        .rows
                        .iter()
                        .map(|&i| &rows[i])
                        .filter(|row| whole || row.matching)
                        .collect();
                    let mut unit = UnitPaths::new(rows[0].album_id.clone(), true);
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
        "SELECT album_id, path, disc, track, added, dismas_length(fields) FROM tracks
         WHERE album_id IS NOT NULL{condition}{hidden_sql}"
    ))?;
    let mut values = filter_values(filter, hidden);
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
                let mut album = UnitPaths::new(track.album_id, false);
                album.push(track.path, track.added, track.length);
                albums.push(album);
            }
        }
    }
    albums
}

// A unit that a rule found, see `Unit`, with what it's picked and sorted by
// that's known without reading its first track, see `First`
struct Found {
    album_id: String,
    // Its tracks, in the order of their album
    paths: Vec<PathBuf>,
    // Whether it's a recording of a work, under `by:work` and
    // `by:whole-work`, rather than a track that isn't part of one
    work: bool,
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
    // tracks of the queue (`Track::shuffle_artist()`): the composers of a
    // movement, and the artist of any other track
    fn shuffle_artist(&self) -> Option<String> {
        let movement = self.fields.as_deref().is_some_and(|fields| {
            field_values(fields, &[FieldCode::Is]).any(|flag| flag == Flag::Movement.name())
        });
        if movement && !self.entry.composers.is_empty() {
            Some(
                self.entry
                    .composers
                    .iter()
                    .map(|composer| &composer.name)
                    .join(", "),
            )
        } else {
            self.entry.artist.clone()
        }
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

// The codes of the fields of a field with numbers whose value for a unit
// is its first track's, see `Units::value()`
fn field_number(field: Field) -> Option<&'static [FieldCode]> {
    match field.source() {
        search_query::Source::Tags(codes) if field.kind() == Kind::Number => Some(codes),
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
                 added,
                 known_lengths,
             }| {
                let mut found = Found {
                    album_id,
                    work,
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

// How long each unit is, in whole seconds, as Play a Random Work counts a
// recording: a track whose length isn't known as long as its unit's others
// on average, and a unit with none known as long as the median unit; none
// when no unit's length is known
fn unit_lengths(found: &[Found]) -> Vec<Option<u64>> {
    let own: Vec<Option<u64>> = found
        .iter()
        .map(|unit| units_length(&unit.known_lengths, unit.paths.len()))
        .collect();
    let median = median_length(own.iter().flatten().copied());
    own.into_iter().map(|length| length.or(median)).collect()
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
    stats: Arc<PathStats>,
    // For the shuffle, which goes by how long ago the tracks were heard
    now: i64,
    // See `RuleTracks`
    library_id: String,
    last_arrival: i64,
}

impl Units {
    // The tracks of the units the directives give, see `directed()`
    fn into_tracks(mut self, directives: &Directives, rng: &mut (impl Rng + ?Sized)) -> RuleTracks {
        let order = self.directed(directives, rng);
        let mut tracks = RuleTracks {
            units: order.len(),
            matched_units: self.found.len(),
            works: order.iter().filter(|&&unit| self.found[unit].work).count(),
            matched_works: self.found.iter().filter(|unit| unit.work).count(),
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
            tracks.paths.append(&mut self.found[unit].paths);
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
        let all: Vec<usize> = (0..self.found.len()).collect();
        let Some(limit) = directives.limit else {
            return self.order(&all, sort, rng);
        };
        let picked = limited(self.order(&all, pick, rng), limit, &self.lengths);
        // As they were picked, so that a random order isn't drawn again
        if sort == pick {
            return picked;
        }
        self.order(&picked, sort, rng)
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
        let (ranked, random) = match keys.split_last() {
            Some((last, before)) if last.by.is_random() => (before, Some(last.by)),
            _ => (keys, None),
        };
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
        let mut order: Vec<usize> = (0..among.len()).collect();
        order.sort_by(|&a, &b| sort::compare_ranks(&ranks, a, b));
        order
            .chunk_by(|&a, &b| sort::compare_ranks(&ranks, a, b).is_eq())
            .flat_map(|tied| {
                let tied: Vec<usize> = tied.iter().map(|&i| among[i]).collect();
                self.random_order(tied, random, rng)
            })
            .collect()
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
            SortBy::Field(field) => {
                let values: Vec<Option<i64>> =
                    among.iter().map(|&unit| self.value(unit, field)).collect();
                sort::ranks_by(&values, key.descending)
            }
            // Only last, and taken apart from the others, see `order()`
            SortBy::Random | SortBy::Shuffle => vec![Some(0); among.len()],
        }
    }

    // The value of a field with numbers for a unit, if it has one: for the
    // play stats, its most played track's plays, and the last time one of
    // its tracks was heard or marked; the earliest time one was added; its
    // length; and for the others, its first track's
    fn value(&self, unit: usize, field: Field) -> Option<i64> {
        let found = &self.found[unit];
        match field {
            Field::Plays => Some(i64::from(found.plays)),
            Field::Played => found.played,
            Field::Favorited => found.favorited,
            Field::Added => Some(found.added),
            Field::Length => self.lengths[unit].and_then(|length| i64::try_from(length).ok()),
            _ => {
                let codes = field_number(field)?;
                field_values(self.firsts[unit].fields.as_deref()?, codes)
                    .next()?
                    .parse()
                    .ok()
            }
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
