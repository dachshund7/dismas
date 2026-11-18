// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The order of a shuffle. It's still random, but it goes by the play stats:
// the tracks heard in the last few days tend to go toward the end, and the
// tracks played often that haven't been heard for a while tend to come
// early. The movements of a work move together, in their order, and the
// same artist doesn't come twice in a row when other artists can come in
// between.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque},
    ops::Range,
};

use itertools::Itertools;
use rand::{Rng, RngExt};

use crate::play_stats::TrackStats;

const DAY: f64 = 24.0 * 60.0 * 60.0;
// A track heard just now has a tenth of the weight of a track never heard,
const FLOOR: f64 = 0.1;
// and it gets halfway back to the weight of a track never heard in a week
const HALF_LIFE: f64 = 7.0 * DAY;
// A track played this many times has twice the weight of one never played,
// once it hasn't been heard for a while
const FAVORITE_PLAYS: u32 = 10;

// What the shuffle knows of a track
#[derive(Clone, Debug, Default)]
pub(crate) struct Entry {
    // Whether the track is a movement that continues the work of the
    // track before it, as in the headers of the queue (`continues_work()`)
    pub(crate) continues_work: bool,
    // The artist that shouldn't come twice in a row, see `artist()`.
    // Tracks without one are never the same artist as another. Only the
    // first track of a unit is read, so the movements that continue a work
    // can be left without
    pub(crate) artist: Option<String>,
    // None for a track never heard
    pub(crate) stats: Option<TrackStats>,
}

// The artist of a track that the shuffle keeps from coming twice in a
// row: for a `movement`, its `composers`, the ones its work is listed
// under, as the queue's headers name them (not the Composer tag's, which
// can also name an arranger, or whoever finished the work); for any other
// track, its `artist`. The queue's tracks (`Track::shuffle_artist()`) and a
// smart playlist's units both go by this, so that they shuffle alike
pub(crate) fn artist<'a>(
    movement: bool,
    mut composers: impl Iterator<Item = &'a str>,
    artist: Option<&str>,
) -> Option<String> {
    let composers = if movement {
        composers.join(", ")
    } else {
        String::new()
    };
    if composers.is_empty() {
        artist.map(ToString::to_string)
    } else {
        Some(composers)
    }
}

// A track, or the movements of a work that are next to each other, which
// the shuffle moves together
#[derive(Debug)]
struct Unit {
    // The positions of the tracks
    tracks: Range<usize>,
    // An id for the artist, the same for the same artist in any case
    artist: Option<usize>,
    weight: f64,
}

// The positions of the tracks in their shuffled order. The track to keep
// comes first, with the other movements of its work around it; the tracks
// that came before it are shuffled too
pub(crate) fn shuffled_order(
    entries: &[Entry],
    keep: Option<usize>,
    now: i64,
    rng: &mut (impl Rng + ?Sized),
) -> Vec<usize> {
    let mut units = units(entries, now);
    let kept = keep
        .and_then(|keep| units.iter().position(|unit| unit.tracks.contains(&keep)))
        .map(|pos| units.remove(pos));

    // A random order where each unit is more likely to come before another
    // the more weight it has
    let mut keyed: Vec<(f64, Unit)> = units
        .into_iter()
        .map(|unit| (weighted_key(unit.weight, rng), unit))
        .collect();
    keyed.sort_by(|a, b| b.0.total_cmp(&a.0));
    let weighted: Vec<Unit> = keyed.into_iter().map(|(_, unit)| unit).collect();

    let last = kept.as_ref().and_then(|unit| unit.artist);
    kept.into_iter()
        .chain(spread_artists(weighted, last))
        .flat_map(|unit| unit.tracks)
        .collect()
}

// The positions of the tracks in units: the movements of the same work
// next to each other are one, and every other track is one of its own.
// `continues_work` says for each track whether it continues the work of
// the track before it. Sorting moves the same units
pub(super) fn work_units(continues_work: impl IntoIterator<Item = bool>) -> Vec<Range<usize>> {
    let mut units: Vec<Range<usize>> = Vec::new();
    for (pos, continues) in continues_work.into_iter().enumerate() {
        match units.last_mut() {
            Some(unit) if continues => unit.end = pos + 1,
            _ => units.push(pos..pos + 1),
        }
    }
    units
}

// The units of the tracks, each with the artist of its first track and the
// weight of all its tracks
fn units(entries: &[Entry], now: i64) -> Vec<Unit> {
    units_with(entries, &mut Artists::default(), Some(now))
}

// The ids of the artists, the same for the same artist in any case
#[derive(Default)]
struct Artists(HashMap<String, usize>);

impl Artists {
    fn id(&mut self, artist: &str) -> usize {
        let next = self.0.len();
        *self.0.entry(artist.to_lowercase()).or_insert(next)
    }
}

// The same, with the ids of `artists`, and weighed by what was heard of them
// at `now`, or else all with the same weight
fn units_with(entries: &[Entry], artists: &mut Artists, now: Option<i64>) -> Vec<Unit> {
    work_units(entries.iter().map(|entry| entry.continues_work))
        .into_iter()
        .map(|tracks| {
            let artist = entries[tracks.start]
                .artist
                .as_deref()
                .map(|artist| artists.id(artist));
            let stats = entries[tracks.clone()]
                .iter()
                .filter_map(|entry| entry.stats);
            Unit {
                weight: now.map_or(1.0, |now| weight(stats, now)),
                tracks,
                artist,
            }
        })
        .collect()
}

// Where a track goes once arriving tracks are mixed in, see
// `mixed_in_order()`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Mixed {
    // One of the tracks to come, by its place among them
    ToCome(usize),
    // One of the tracks that arrive, by its place among them
    Arriving(usize),
}

// The tracks to come of a queue in a shuffled order, with tracks that
// arrive mixed in among them, as a new track that matches a smart playlist
// the queue follows. Nothing else moves: the tracks to come keep their
// order, and each unit that arrives takes the place it would have in a
// shuffle of them all, given the order the others have, see
// `drawn_order()`, and is then put off past the units of its artist, see
// `put_off()`. The weights go by the play stats at `now`, as in the
// shuffle, or are all the same without it, as in a rule's random order.
// The places are between units, so a work's movements aren't split, and
// those that arrive go in together; `before` is the artist of the unit just
// before the tracks to come, if any. It takes a time in line with the
// number of units, as a music folder added can bring tens of thousands of
// tracks into a queue as long, on the main thread
pub(crate) fn mixed_in_order(
    before: Option<&str>,
    to_come: &[Entry],
    arriving: &[Entry],
    now: Option<i64>,
    rng: &mut (impl Rng + ?Sized),
) -> Vec<Mixed> {
    let mut artists = Artists::default();
    let before = before.map(|artist| artists.id(artist));
    let to_come = units_with(to_come, &mut artists, now);
    let arriving = units_with(arriving, &mut artists, now);
    let n_artists = artists.0.len();
    let order = put_off(drawn_order(to_come, arriving, rng), before, None, n_artists);
    // Those with no place apart later look for one earlier, the closest
    let mut order = put_off(order.into_iter().rev().collect(), None, before, n_artists);
    order.reverse();
    order
        .into_iter()
        .flat_map(|placed| {
            let arriving = placed.arriving;
            placed.unit.tracks.map(move |track| {
                if arriving {
                    Mixed::Arriving(track)
                } else {
                    Mixed::ToCome(track)
                }
            })
        })
        .collect()
}

// A unit in the order of `mixed_in_order()`
struct Placed {
    unit: Unit,
    arriving: bool,
    // Whether it's yet to be put apart from its artist, see `put_off()`
    moves: bool,
}

// The units to come, in their order, with those that arrive each where a
// shuffle of them all would put it, given that order. The weighted order of
// `shuffled_order()` (Efraimidis and Spirakis's keys, which give a
// Plackett–Luce order) is that of a race where each unit is out at a time
// drawn from an exponential law whose rate is its weight. Given the order
// the units to come are out in, the time from one to the next is drawn from
// the law whose rate is the sum of the weights of those still in, whichever
// is next, so their times are drawn that way; those that arrive are out at
// times drawn by their own weights, and each goes before the first unit to
// come that's out after it. A unit of weight w that didn't go before an
// earlier unit then goes before unit k with a chance of w / (S + w), where
// S is the sum of the weights of unit k and those after it, so a track
// never heard comes as early as it would in a shuffle of them all; and
// those that arrive are in a weighted order among themselves too
fn drawn_order(
    to_come: Vec<Unit>,
    arriving: Vec<Unit>,
    rng: &mut (impl Rng + ?Sized),
) -> Vec<Placed> {
    // The sums of the weights from each unit to come to the last
    let mut sums: Vec<f64> = to_come
        .iter()
        .rev()
        .scan(0.0, |sum, unit| {
            *sum += unit.weight;
            Some(*sum)
        })
        .collect();
    sums.reverse();
    let mut time = 0.0;
    let times: Vec<f64> = sums
        .into_iter()
        .map(|sum| {
            time += race_time(sum, rng);
            time
        })
        .collect();
    let mut arriving: Vec<(f64, Unit)> = arriving
        .into_iter()
        .map(|unit| (race_time(unit.weight, rng), unit))
        .collect();
    arriving.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut order = Vec::with_capacity(to_come.len() + arriving.len());
    let arrived = |(_, unit)| Placed {
        unit,
        arriving: true,
        moves: true,
    };
    let mut arriving = arriving.into_iter().peekable();
    for (unit, time) in to_come.into_iter().zip(times) {
        while let Some(unit) = arriving.next_if(|(at, _)| *at < time) {
            order.push(arrived(unit));
        }
        order.push(Placed {
            unit,
            arriving: false,
            moves: false,
        });
    }
    order.extend(arriving.map(arrived));
    order
}

// A time drawn from the exponential law of `rate`, see `drawn_order()`
fn race_time(rate: f64, rng: &mut (impl Rng + ?Sized)) -> f64 {
    -weighted_key(rate, rng)
}

// Puts off each unit to be put apart from its artist, `Placed::moves`, to
// the first place from where it is at which it isn't next to a unit of its
// artist, keeping the other units in their order; `before` is the artist of
// the unit before the first place, and `after` that of the unit after the
// last. A unit without an artist never clashes. The units that move go in
// the order they came, the first one that can go first, each where its
// artist is neither that of the unit before nor that of the next unit that
// stays, so that one is put off a place further than it would need to be
// when another that moves would have gone in between. Those that find no
// place stay where they were, still to move: the same done on the order
// reversed puts them at the closest place earlier, or else they stay, as
// when they're next to their artist everywhere
fn put_off(
    order: Vec<Placed>,
    before: Option<usize>,
    after: Option<usize>,
    n_artists: usize,
) -> Vec<Placed> {
    let mut waiting = Waiting::new(n_artists);
    // With an empty place where each that moves was
    let mut placed: Vec<Option<Placed>> = Vec::with_capacity(order.len());
    let mut last = before;
    let mut order = order.into_iter().peekable();
    loop {
        while let Some(unit) = order.next_if(|unit| unit.moves) {
            waiting.push(unit, placed.len());
            placed.push(None);
        }
        let next = order.next();
        let next_artist = next.as_ref().map_or(after, |unit| unit.unit.artist);
        while let Some(unit) = waiting.pop(last, next_artist) {
            last = unit.unit.artist;
            placed.push(Some(Placed {
                moves: false,
                ..unit
            }));
        }
        let Some(next) = next else {
            break;
        };
        last = next.unit.artist;
        placed.push(Some(next));
    }
    for (unit, at) in waiting.into_left() {
        placed[at] = Some(unit);
    }
    placed.into_iter().flatten().collect()
}

// The units that wait for a place in `put_off()`, with where each was, by
// artist, so that the first that can go next is found at once: the units of
// two artists at most can't
struct Waiting {
    // The units of each artist, by its id, and last those without one, in
    // the order they came, each with its number in that order
    queues: Vec<VecDeque<(usize, Placed, usize)>>,
    // The number of the first unit of each queue with units, and the queue
    firsts: BTreeMap<usize, usize>,
    n_pushed: usize,
}

impl Waiting {
    fn new(n_artists: usize) -> Self {
        Self {
            queues: (0..=n_artists).map(|_| VecDeque::new()).collect(),
            firsts: BTreeMap::new(),
            n_pushed: 0,
        }
    }

    // The queue of the units without an artist
    fn without_artist(&self) -> usize {
        self.queues.len() - 1
    }

    // A unit that waits, which was at `at`
    fn push(&mut self, unit: Placed, at: usize) {
        let queue = unit.unit.artist.unwrap_or_else(|| self.without_artist());
        let number = self.n_pushed;
        self.n_pushed += 1;
        if self.queues[queue].is_empty() {
            self.firsts.insert(number, queue);
        }
        self.queues[queue].push_back((number, unit, at));
    }

    // The first unit that waits whose artist is neither `last` nor `next`
    fn pop(&mut self, last: Option<usize>, next: Option<usize>) -> Option<Placed> {
        let without_artist = self.without_artist();
        let (number, queue) = self
            .firsts
            .iter()
            .map(|(&number, &queue)| (number, queue))
            .find(|&(_, queue)| {
                queue == without_artist || (Some(queue) != last && Some(queue) != next)
            })?;
        self.firsts.remove(&number);
        let (_, unit, _) = self.queues[queue].pop_front()?;
        if let Some(&(next_number, ..)) = self.queues[queue].front() {
            self.firsts.insert(next_number, queue);
        }
        Some(unit)
    }

    // Those that found no place, with where each was
    fn into_left(self) -> impl Iterator<Item = (Placed, usize)> {
        self.queues
            .into_iter()
            .flatten()
            .map(|(_, unit, at)| (unit, at))
    }
}

// How likely tracks heard together are to come early, like the movements
// of a work, or the tracks of an album: they were heard when the last of
// them heard was, and played as often as the one played the most. The
// stats are those of the tracks that were heard
pub(crate) fn weight(stats: impl Iterator<Item = TrackStats> + Clone, now: i64) -> f64 {
    let last_heard = stats.clone().map(|stats| stats.last_heard).max();
    let plays = stats.map(|stats| stats.plays).max().unwrap_or(0);
    let age = last_heard.map(|last_heard| now.saturating_sub(last_heard));
    freshness(age) * favorite(plays)
}

// The position of one of the weights, picked at random, each the more
// likely the more weight it has: the one whose key would come first in
// `shuffled_order()`
pub(crate) fn weighted_pick(weights: &[f64], rng: &mut (impl Rng + ?Sized)) -> Option<usize> {
    weights
        .iter()
        .map(|weight| weighted_key(*weight, rng))
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(pos, _)| pos)
}

// A random key for a weight, larger the more weight it has: of weights a
// and b, a's key is the larger with a probability of a / (a + b). It's
// Efraimidis and Spirakis's key, u^(1/w) for a random u in (0, 1],
// through its logarithm
fn weighted_key(weight: f64, rng: &mut (impl Rng + ?Sized)) -> f64 {
    let u: f64 = rng.random();
    (1.0 - u).ln() / weight
}

// From a tenth, for a track heard just now, to 1, for a track not heard
// for weeks or never heard, given the seconds since it was last heard
fn freshness(age: Option<i64>) -> f64 {
    match age {
        None => 1.0,
        // A time in the future, after the clock was changed, is now
        Some(age) => 1.0 - (1.0 - FLOOR) * (-(age.max(0) as f64) / HALF_LIFE).exp2(),
    }
}

// From 1, for a track never played, to 2 for the tracks played the most
fn favorite(plays: u32) -> f64 {
    1.0 + f64::from(plays.min(FAVORITE_PLAYS)) / f64::from(FAVORITE_PLAYS)
}

// Puts off the units whose artist is the one just before, so the same
// artist doesn't come twice in a row, while keeping as much as possible of
// the order they're in. An artist with more units than all the others
// together can't be kept apart, but its runs are kept as short as they can
// be, rather than piling up at the end. Each unit placed is the first unit
// left whose artist `Spread::allows()`, or else the first unit left
fn spread_artists(units: Vec<Unit>, last: Option<usize>) -> Vec<Unit> {
    let mut spread = Spread::new(&units, last);
    let mut left = Left::new(&units, spread.left.len());
    let mut units: Vec<Option<Unit>> = units.into_iter().map(Some).collect();
    let mut order = Vec::with_capacity(units.len());
    while let Some(pos) = left.next(&spread) {
        let Some(unit) = units[pos].take() else {
            break;
        };
        left.take(pos, unit.artist);
        spread.place(unit.artist);
        order.push(unit);
    }
    order
}

// The units left to place, by their positions in the order they're in,
// so that a library's worth of them is spread out quickly. Whether a unit
// can come next goes by its artist alone, so the one placed is always the
// first unit left of its artist, or of the units without one, and only
// those first units are looked at
struct Left {
    // The positions of the units of each artist, by its id, and last of
    // the units without one, in order
    queues: Vec<VecDeque<usize>>,
    // The first position in each queue with units left, and the queue
    firsts: BTreeMap<usize, usize>,
}

impl Left {
    fn new(units: &[Unit], n_artists: usize) -> Self {
        let mut queues = vec![VecDeque::new(); n_artists + 1];
        for (pos, unit) in units.iter().enumerate() {
            queues[unit.artist.unwrap_or(n_artists)].push_back(pos);
        }
        let firsts = queues
            .iter()
            .enumerate()
            .filter_map(|(queue, positions)| Some((*positions.front()?, queue)))
            .collect();
        Self { queues, firsts }
    }

    // The queue of the units of an artist, or of those without one
    fn queue(&self, artist: Option<usize>) -> usize {
        artist.unwrap_or(self.queues.len() - 1)
    }

    // The position of the unit to place next. Whether an artist is allowed
    // to come next is the same for all of them, and for the units without
    // one, but the artist placed last and the one with the most units left,
    // see `Spread::allows()`: so those two are asked on their own, and the
    // others are passed over all together when they aren't allowed
    fn next(&self, spread: &Spread) -> Option<usize> {
        let (&first, _) = self.firsts.first_key_value()?;
        let own = [spread.most.0, spread.last.map(|(artist, _)| artist)];
        let is_own = |queue: usize| own.contains(&Some(queue));
        let allowed = if spread.allows(None) {
            // At most the first units of the two are passed over
            self.firsts
                .iter()
                .find(|&(_, &queue)| !is_own(queue) || spread.allows(Some(queue)))
                .map(|(&pos, _)| pos)
        } else {
            own.into_iter()
                .flatten()
                .filter_map(|artist| Some((artist, *self.queues[artist].front()?)))
                .filter(|&(artist, _)| spread.allows(Some(artist)))
                .map(|(_, pos)| pos)
                .min()
        };
        Some(allowed.unwrap_or(first))
    }

    // Takes the unit at `pos`, the first of its artist's
    fn take(&mut self, pos: usize, artist: Option<usize>) {
        let queue = self.queue(artist);
        debug_assert_eq!(self.queues[queue].front(), Some(&pos));
        self.queues[queue].pop_front();
        self.firsts.remove(&pos);
        if let Some(&next) = self.queues[queue].front() {
            self.firsts.insert(next, queue);
        }
    }
}

// The units left to place, by artist, to tell which artists can come next
struct Spread {
    // The number of units left of each artist
    left: Vec<usize>,
    // The number of units left, with an artist or not
    n_left: usize,
    // The artist of the unit placed last, and the number of its units in a
    // row so far
    last: Option<(usize, usize)>,
    // The most units of the same artist in a row: 1, unless an artist has
    // more units than all the others together
    max_run: usize,
    // The artist with the most units left, the first by id of those with
    // as many, and the number of units of the artists with the most and the
    // second most
    most: (Option<usize>, usize, usize),
    // The artists with units left, those with the most first, then by id,
    // which `most` is read from
    by_count: BTreeSet<(Reverse<usize>, usize)>,
}

impl Spread {
    fn new(units: &[Unit], last: Option<usize>) -> Self {
        let n_artists = units
            .iter()
            .filter_map(|unit| unit.artist)
            .chain(last)
            .max()
            .map_or(0, |max| max + 1);
        let mut left = vec![0; n_artists];
        for artist in units.iter().filter_map(|unit| unit.artist) {
            left[artist] += 1;
        }
        let by_count = left
            .iter()
            .enumerate()
            .filter(|&(_, &left)| left > 0)
            .map(|(artist, &left)| (Reverse(left), artist))
            .collect();
        let mut spread = Self {
            left,
            n_left: units.len(),
            last: last.map(|artist| (artist, 1)),
            max_run: 1,
            most: (None, 0, 0),
            by_count,
        };

        // The units of an artist, with the run of the last one before them,
        // go in runs between the units of the other artists, which make
        // room for one run more than there are of them
        spread.max_run = (0..n_artists)
            .map(|artist| {
                let run = spread.run(artist);
                let others = spread.n_left - spread.left[artist];
                (spread.left[artist] + run).div_ceil(others + 1)
            })
            .fold(1, usize::max);
        spread.count_most();
        spread
    }

    // The number of units of the artist in a row just before
    fn run(&self, artist: usize) -> usize {
        match self.last {
            Some((last, run)) if last == artist => run,
            _ => 0,
        }
    }

    fn count_most(&mut self) {
        let mut counts = self.by_count.iter();
        self.most = match (counts.next(), counts.next()) {
            (Some(&(Reverse(most), artist)), second) => (
                Some(artist),
                most,
                second.map_or(0, |&(Reverse(count), _)| count),
            ),
            (None, _) => (None, 0, 0),
        };
    }

    // Whether a unit of the artist can come next, leaving room for all
    // the units left in runs no longer than `max_run`
    fn allows(&self, artist: Option<usize>) -> bool {
        // The units left after it
        let n_left = self.n_left - 1;
        if let Some(artist) = artist {
            let run = self.run(artist) + 1;
            let left = self.left[artist] - 1;
            if run > self.max_run || left + run > self.max_run * (n_left - left + 1) {
                return false;
            }
        }
        // Of the other artists, the one with the most units left is the
        // only one that could be short of room. So every artist but the one
        // placed last and the one with the most is allowed when a unit
        // without an artist is: it has no run, as `max_run` is at least 1,
        // and fewer units than the one with the most, which has room.
        // `Left::next()` asks about a unit without an artist even when none
        // is left, and the one with the most can then have every unit left,
        // which leaves it no room: so 1 is added before `other` is taken
        // away, which would go below zero the other way round
        let other = if artist.is_some() && artist == self.most.0 {
            self.most.2
        } else {
            self.most.1
        };
        other <= self.max_run * (n_left + 1 - other)
    }

    fn place(&mut self, artist: Option<usize>) {
        self.n_left -= 1;
        if let Some(artist) = artist {
            let left = self.left[artist];
            self.by_count.remove(&(Reverse(left), artist));
            if left > 1 {
                self.by_count.insert((Reverse(left - 1), artist));
            }
        }
        self.last = artist.map(|artist| {
            self.left[artist] -= 1;
            (artist, self.run(artist) + 1)
        });
        self.count_most();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::{SeedableRng, rngs::StdRng};

    const NOW: i64 = 1_800_000_000;
    const DAY: i64 = 24 * 60 * 60;

    fn seeded(seed: u64) -> StdRng {
        StdRng::seed_from_u64(seed)
    }

    fn track(artist: &str) -> Entry {
        Entry {
            artist: Some(artist.to_string()),
            ..Entry::default()
        }
    }

    fn heard(artist: &str, plays: u32, days_ago: i64) -> Entry {
        Entry {
            stats: Some(TrackStats {
                plays,
                last_heard: NOW - days_ago * DAY,
            }),
            ..track(artist)
        }
    }

    // The movements of a work, each after the first continuing it
    fn work(movements: usize) -> impl Iterator<Item = Entry> {
        (0..movements).map(|i| Entry {
            continues_work: i > 0,
            ..track("Beethoven")
        })
    }

    // The same tracks, each once
    fn is_permutation(order: &[usize], n: usize) -> bool {
        let mut sorted = order.to_vec();
        sorted.sort_unstable();
        sorted == (0..n).collect::<Vec<_>>()
    }

    // The mean position of some tracks over many shuffles
    fn mean_position(entries: &[Entry], tracks: Range<usize>) -> f64 {
        let mut sum = 0;
        let mut count = 0;
        for seed in 0..200 {
            let order = shuffled_order(entries, None, NOW, &mut seeded(seed));
            for (pos, track) in order.iter().enumerate() {
                if tracks.contains(track) {
                    sum += pos;
                    count += 1;
                }
            }
        }
        sum as f64 / f64::from(count)
    }

    // How often the first track comes before the second one
    fn comes_first(entries: &[Entry]) -> f64 {
        let first = (0..1000)
            .filter(|&seed| shuffled_order(entries, None, NOW, &mut seeded(seed))[0] == 0)
            .count();
        first as f64 / 1000.0
    }

    #[test]
    fn freshness_grows_back_with_time() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(freshness(Some(0)), FLOOR));
        assert!(close(freshness(None), 1.0));
        let ages = [0, 1, 2, 7, 14, 30, 365].map(|days| freshness(Some(days * DAY)));
        assert!(ages.windows(2).all(|pair| pair[0] < pair[1]), "{ages:?}");
        assert!(close(freshness(Some(7 * DAY)), 0.55));
        assert!(freshness(Some(365 * DAY)) > 0.999);
        // The clock was set back
        assert!(close(freshness(Some(-DAY)), FLOOR));
    }

    #[test]
    fn a_shuffle_has_every_track_once() {
        let entries: Vec<Entry> = (0..20)
            .map(|i| heard(&format!("{}", i % 3), i, i64::from(i)))
            .collect();
        for seed in 0..20 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert!(is_permutation(&order, 20), "{order:?}");
        }
    }

    #[test]
    fn the_kept_track_comes_first() {
        let entries: Vec<Entry> = (0..10).map(|i| track(&format!("{i}"))).collect();
        for seed in 0..20 {
            let order = shuffled_order(&entries, Some(6), NOW, &mut seeded(seed));
            assert_eq!(order[0], 6);
            assert!(is_permutation(&order, 10));
        }
    }

    #[test]
    fn the_movements_of_a_work_stay_together_in_order() {
        let mut entries: Vec<Entry> = (0..6).map(|i| track(&format!("{i}"))).collect();
        // Two works next to each other, then the first one again
        entries.splice(2..2, work(4));
        entries.splice(6..6, work(3));
        entries.extend(work(1));
        let n = entries.len();

        let mut apart = false;
        for seed in 0..50 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert!(is_permutation(&order, n));
            let fifth = order.iter().position(|&t| t == 2).unwrap();
            assert_eq!(order[fifth..fifth + 4], [2, 3, 4, 5]);
            let seventh = order.iter().position(|&t| t == 6).unwrap();
            assert_eq!(order[seventh..seventh + 3], [6, 7, 8]);
            apart |= seventh != fifth + 4 && fifth != seventh + 3;
        }
        assert!(apart, "the works were always next to each other");
    }

    #[test]
    fn a_work_played_again_is_a_unit_of_its_own() {
        // Two recordings of a work, or the same one added twice
        let entries: Vec<Entry> = work(3).chain(work(3)).collect();
        let units: Vec<Range<usize>> = units(&entries, NOW)
            .into_iter()
            .map(|unit| unit.tracks)
            .collect();
        assert_eq!(units, [0..3, 3..6]);
    }

    #[test]
    fn work_units_join_the_movements_that_continue_a_work() {
        let units = work_units([false, true, true, false, false, true]);
        assert_eq!(units, [0..3, 3..4, 4..6]);
        // A first track that says it continues one has nothing to continue
        let units = work_units([true, true]);
        assert_eq!((units.len(), &units[0]), (1, &(0..2)));
        assert_eq!(work_units([]), Vec::<Range<usize>>::new());
    }

    #[test]
    fn a_kept_movement_keeps_its_work_first() {
        let mut entries: Vec<Entry> = (0..5).map(|i| track(&format!("{i}"))).collect();
        entries.extend(work(4));
        for seed in 0..20 {
            let order = shuffled_order(&entries, Some(6), NOW, &mut seeded(seed));
            assert_eq!(order[..4], [5, 6, 7, 8]);
            assert!(is_permutation(&order, 9));
        }
    }

    #[test]
    fn tracks_heard_recently_tend_to_come_last() {
        // Each track by its own artist, so that only the play stats count;
        // in a plain shuffle, both would be at 9.5 on average
        let mut entries: Vec<Entry> = (0..10).map(|i| heard(&format!("{i}"), 1, 0)).collect();
        entries.extend((10..20).map(|i| track(&format!("{i}"))));
        let recent = mean_position(&entries, 0..10);
        let never = mean_position(&entries, 10..20);
        assert!(
            recent > 12.0 && never < 7.0,
            "recent: {recent}, never: {never}"
        );

        // A track heard months ago is like one never heard
        let first = comes_first(&[heard("a", 0, 90), track("b")]);
        assert!((0.45..0.55).contains(&first), "{first}");
    }

    #[test]
    fn favorites_not_heard_for_a_while_tend_to_come_first() {
        let first = comes_first(&[heard("a", 20, 90), track("b")]);
        assert!(first > 0.6, "{first}");

        // Unless they were heard today
        let first = comes_first(&[heard("a", 20, 0), track("b")]);
        assert!(first < 0.3, "{first}");
    }

    #[test]
    fn the_same_artist_never_comes_twice_in_a_row_with_others_in_between() {
        let entries: Vec<Entry> = (0..15)
            .map(|i| heard(["A", "b", "C"][i % 3], (i % 4) as u32, (i % 5) as i64))
            .collect();
        for seed in 0..50 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert!(is_permutation(&order, 15));
            let artists: Vec<usize> = order.iter().map(|&t| t % 3).collect();
            assert!(
                artists.windows(2).all(|pair| pair[0] != pair[1]),
                "{artists:?}"
            );
        }

        // Artists are the same in any case
        let entries = [track("Nina Simone"), track("nina simone"), track("Other")];
        for seed in 0..20 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert_eq!(order[1], 2, "{order:?}");
        }
    }

    // The most tracks of the same artist in a row
    fn longest_run(entries: &[Entry], order: &[usize]) -> usize {
        let artists: Vec<Option<String>> = order
            .iter()
            .map(|&t| entries[t].artist.as_ref().map(|a| a.to_lowercase()))
            .collect();
        let mut longest = 0;
        let mut run = 0;
        for (i, artist) in artists.iter().enumerate() {
            run = if artist.is_some() && i > 0 && artists[i - 1] == *artist {
                run + 1
            } else {
                1
            };
            longest = longest.max(run);
        }
        longest
    }

    #[test]
    fn an_artist_with_most_of_the_tracks_has_runs_as_short_as_they_can_be() {
        // 8 tracks by A can't be in runs shorter than 3 with 2 tracks by B
        // between them
        let entries: Vec<Entry> = (0..10)
            .map(|i| track(if i < 8 { "A" } else { "B" }))
            .collect();
        for seed in 0..50 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert!(is_permutation(&order, 10));
            assert_eq!(longest_run(&entries, &order), 3, "{order:?}");
        }
    }

    #[test]
    fn artists_are_spread_out_whatever_the_tracks() {
        // Playlists of a few artists, some tracks without one, and a track
        // to keep or not
        let mut rng = seeded(0);
        for _ in 0..300 {
            let n = rng.random_range(1..30);
            let n_artists = rng.random_range(1..6);
            let entries: Vec<Entry> = (0..n)
                .map(|_| match rng.random_range(0..=n_artists) {
                    0 => Entry::default(),
                    artist => heard(
                        &artist.to_string(),
                        rng.random_range(0..20),
                        rng.random_range(0..60),
                    ),
                })
                .collect();
            let keep = rng.random_bool(0.5).then(|| rng.random_range(0..n));

            // The shortest runs the artists allow: those of the artist with
            // the most tracks, between the tracks of the others
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for artist in entries.iter().filter_map(|entry| entry.artist.as_deref()) {
                *counts.entry(artist).or_default() += 1;
            }
            let shortest = counts
                .values()
                .map(|&count| count.div_ceil(n - count + 1))
                .fold(1, usize::max);

            let order = shuffled_order(&entries, keep, NOW, &mut rng);
            assert!(is_permutation(&order, n), "{order:?}");
            if let Some(keep) = keep {
                assert_eq!(order[0], keep);
            }
            // Keeping a track can make the runs one longer, when its artist
            // has the most tracks
            let longest = longest_run(&entries, &order);
            assert!(
                longest <= shortest + usize::from(keep.is_some()),
                "{longest} > {shortest}: {:?}",
                order
                    .iter()
                    .map(|&t| &entries[t].artist)
                    .collect::<Vec<_>>()
            );
        }
    }

    // The spread in its simple form, as it was first written, whose order
    // the quick one must give: each unit asked in turn whether it's
    // allowed, and the artist with the most units left counted again over
    // all the artists after each unit placed. It takes a time that grows
    // with the square of the units
    fn simple_spread(mut units: Vec<Unit>, last: Option<usize>) -> Vec<Unit> {
        let mut spread = Spread::new(&units, last);
        let mut order = Vec::with_capacity(units.len());
        while !units.is_empty() {
            let mut most = (None, 0, 0);
            for (artist, &left) in spread.left.iter().enumerate() {
                if left > most.1 {
                    most = (Some(artist), left, most.1);
                } else if left > most.2 {
                    most.2 = left;
                }
            }
            assert_eq!(spread.most, most);
            let pos = units
                .iter()
                .position(|unit| spread.allows(unit.artist))
                .unwrap_or(0);
            let unit = units.remove(pos);
            spread.place(unit.artist);
            order.push(unit);
        }
        order
    }

    #[test]
    fn the_spread_gives_the_order_of_its_simple_form() {
        let mut rng = seeded(3);
        for case in 0..3000 {
            let n = if case % 100 == 0 {
                rng.random_range(500..3000)
            } else {
                rng.random_range(0..60)
            };
            // A few artists, not all of them with units, one of them with
            // most of the units at times, and some units without an artist
            let n_artists = rng.random_range(1..8);
            let dominant = rng.random_bool(0.3);
            let artists: Vec<Option<usize>> = (0..n)
                .map(|_| {
                    if rng.random_bool(0.1) {
                        None
                    } else if dominant && rng.random_bool(0.6) {
                        Some(0)
                    } else {
                        Some(rng.random_range(0..n_artists))
                    }
                })
                .collect();
            // The artist of a track kept before them, with units or not
            let last = match rng.random_range(0..3) {
                0 => None,
                1 => Some(0),
                _ => Some(rng.random_range(0..n_artists + 2)),
            };
            let units = || -> Vec<Unit> {
                artists
                    .iter()
                    .enumerate()
                    .map(|(i, &artist)| Unit {
                        tracks: i..i + 1,
                        artist,
                        weight: 1.0,
                    })
                    .collect()
            };
            let starts = |order: Vec<Unit>| -> Vec<usize> {
                order.into_iter().map(|unit| unit.tracks.start).collect()
            };
            assert_eq!(
                starts(spread_artists(units(), last)),
                starts(simple_spread(units(), last)),
                "{artists:?}, after {last:?}"
            );
        }
    }

    #[test]
    fn tracks_without_an_artist_are_not_the_same_artist() {
        let entries = [Entry::default(), Entry::default(), Entry::default()];
        let mut orders = std::collections::HashSet::new();
        for seed in 0..50 {
            let order = shuffled_order(&entries, None, NOW, &mut seeded(seed));
            assert!(is_permutation(&order, 3));
            orders.insert(order);
        }
        assert_eq!(orders.len(), 6);
    }

    #[test]
    fn a_single_artist_is_still_shuffled() {
        let entries: Vec<Entry> = (0..10).map(|_| track("A")).collect();
        let order = shuffled_order(&entries, None, NOW, &mut seeded(1));
        assert!(is_permutation(&order, 10));
        assert_ne!(order, (0..10).collect::<Vec<_>>());
    }

    // The tracks to come and those that arrive, in the order they're mixed
    // into, by their places: those that arrive past `n_to_come`
    fn mixed(
        before: Option<&str>,
        to_come: &[Entry],
        arriving: &[Entry],
        now: Option<i64>,
        rng: &mut StdRng,
    ) -> Vec<usize> {
        mixed_in_order(before, to_come, arriving, now, rng)
            .into_iter()
            .map(|mixed| match mixed {
                Mixed::ToCome(track) => track,
                Mixed::Arriving(track) => to_come.len() + track,
            })
            .collect()
    }

    // Without artists, a track that arrives in a queue already shuffled
    // lands where a shuffle of all of them would have put it: the queue's
    // order is drawn as a shuffle draws it, then the track is mixed in
    #[test]
    fn an_arrival_comes_where_a_shuffle_of_them_all_would_put_it() {
        // Tracks heard lately, which tend to come last, and others never
        // heard, as the track that arrives
        let to_come: Vec<Entry> = (0..8)
            .map(|i| Entry {
                stats: (i % 2 == 0).then_some(TrackStats {
                    plays: i,
                    last_heard: NOW - i64::from(i) * DAY,
                }),
                ..Entry::default()
            })
            .collect();
        let arriving = Entry::default();
        let all: Vec<Entry> = to_come.iter().cloned().chain([arriving.clone()]).collect();
        let runs = 4000;
        let mut sum = 0;
        let mut whole = 0;
        for seed in 0..runs {
            let mut rng = seeded(seed);
            let order: Vec<Entry> = shuffled_order(&to_come, None, NOW, &mut rng)
                .into_iter()
                .map(|track| to_come[track].clone())
                .collect();
            let mixed = mixed(
                None,
                &order,
                std::slice::from_ref(&arriving),
                Some(NOW),
                &mut rng,
            );
            sum += mixed.iter().position(|&track| track == 8).unwrap();
            let shuffled = shuffled_order(&all, None, NOW, &mut seeded(runs + seed));
            whole += shuffled.iter().position(|&track| track == 8).unwrap();
        }
        let mean = sum as f64 / runs as f64;
        let in_a_shuffle = whole as f64 / runs as f64;
        assert!(
            (mean - in_a_shuffle).abs() < 0.2,
            "mixed in at {mean}, shuffled at {in_a_shuffle}"
        );
        // Earlier than the middle, as most of the others were heard
        assert!(mean < 3.5, "{mean}");
    }

    #[test]
    fn with_equal_weights_every_place_is_as_likely() {
        let to_come = [
            heard("a", 9, 0),
            Entry::default(),
            heard("b", 0, 1),
            Entry::default(),
        ];
        let mut places = [0; 5];
        for seed in 0..5000 {
            let mixed = mixed(None, &to_come, &[Entry::default()], None, &mut seeded(seed));
            places[mixed.iter().position(|&track| track == 4).unwrap()] += 1;
        }
        assert!(
            places.iter().all(|&count| (880..1120).contains(&count)),
            "{places:?}"
        );
    }

    // The tracks to come keep their order, no work is split, and the
    // movements of a work that arrives go in together, in their order
    #[test]
    fn arrivals_go_between_the_units_to_come() {
        let mut rng = seeded(5);
        for _ in 0..300 {
            let n_to_come = rng.random_range(0..12);
            let mut to_come: Vec<Entry> = Vec::new();
            while to_come.len() < n_to_come {
                if rng.random_bool(0.3) {
                    to_come.extend(work(rng.random_range(2..4)));
                } else {
                    to_come.push(heard(
                        &rng.random_range(0..3).to_string(),
                        rng.random_range(0..5),
                        rng.random_range(0..20),
                    ));
                }
            }
            let mut arriving: Vec<Entry> = (0..rng.random_range(1..4))
                .map(|i| track(&i.to_string()))
                .collect();
            arriving.extend(work(3));
            let n = to_come.len();
            let order = mixed(Some("0"), &to_come, &arriving, Some(NOW), &mut rng);
            assert!(is_permutation(&order, n + arriving.len()), "{order:?}");

            let kept: Vec<usize> = order.iter().copied().filter(|&t| t < n).collect();
            assert_eq!(kept, (0..n).collect::<Vec<_>>());
            let first = order
                .iter()
                .position(|&t| t == n + arriving.len() - 3)
                .unwrap();
            let last = n + arriving.len();
            assert_eq!(order[first..first + 3], [last - 3, last - 2, last - 1]);
            for (place, &t) in order.iter().enumerate() {
                if t < n && t + 1 < n && to_come[t + 1].continues_work {
                    assert_eq!(order[place + 1], t + 1, "{order:?}");
                }
            }
        }
    }

    #[test]
    fn an_arrival_is_kept_apart_from_its_artist() {
        // Only between the two tracks by B is it next to no track by A
        let to_come = [track("A"), track("B"), track("B"), track("A")];
        for seed in 0..200 {
            let order = mixed(None, &to_come, &[track("a")], Some(NOW), &mut seeded(seed));
            assert_eq!(order, [0, 1, 4, 2, 3]);
        }
        // Nor after the track before those to come, such as the current one
        for seed in 0..200 {
            let order = mixed(
                Some("B"),
                &[track("C")],
                &[track("B")],
                Some(NOW),
                &mut seeded(seed),
            );
            assert_eq!(order, [0, 1]);
        }
        // With no place apart, wherever it was drawn
        let mut places = std::collections::HashSet::new();
        for seed in 0..200 {
            let order = mixed(
                Some("A"),
                &[track("A")],
                &[track("A")],
                Some(NOW),
                &mut seeded(seed),
            );
            places.insert(order.iter().position(|&t| t == 1).unwrap());
        }
        assert_eq!(places.len(), 2);
        // A track without an artist goes anywhere
        let mut places = std::collections::HashSet::new();
        for seed in 0..200 {
            let order = mixed(None, &to_come, &[Entry::default()], None, &mut seeded(seed));
            places.insert(order.iter().position(|&t| t == 4).unwrap());
        }
        assert_eq!(places.len(), 5);
    }

    // Those that arrive by the thousand, of the artist of most of the
    // tracks to come, as when a music folder is added, are mixed in at
    // once, and those with no place apart stay where they were drawn
    #[test]
    fn many_arrivals_are_mixed_in_at_once() {
        let mut rng = seeded(11);
        let artist = |i: usize| if i.is_multiple_of(10) { "B" } else { "A" };
        let to_come: Vec<Entry> = (0..20_000).map(|i| track(artist(i))).collect();
        let arriving: Vec<Entry> = (0..20_000).map(|i| track(artist(i + 5))).collect();
        let started = std::time::Instant::now();
        let order = mixed(None, &to_come, &arriving, Some(NOW), &mut rng);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(10),
            "{:?}",
            started.elapsed()
        );
        assert!(is_permutation(&order, 40_000));
        let kept: Vec<usize> = order.iter().copied().filter(|&t| t < 20_000).collect();
        assert_eq!(kept, (0..20_000).collect::<Vec<_>>());
        // Every B that arrived found a place between two As
        let artist_of = |t: usize| {
            if t < 20_000 {
                artist(t)
            } else {
                artist(t - 20_000 + 5)
            }
        };
        let next_to_b = order
            .windows(2)
            .filter(|pair| artist_of(pair[0]) == "B" && artist_of(pair[1]) == "B")
            .count();
        assert_eq!(next_to_b, 0);
    }

    // Each placed counts for those after it, so those that arrive are
    // shuffled among themselves too, also with nothing to come
    #[test]
    fn arrivals_are_shuffled_among_themselves() {
        let arriving = [track("A"), track("B")];
        let mut orders = std::collections::HashSet::new();
        for seed in 0..50 {
            let order = mixed(None, &[], &arriving, Some(NOW), &mut seeded(seed));
            assert!(is_permutation(&order, 2));
            orders.insert(order);
        }
        assert_eq!(orders.len(), 2);
    }

    #[test]
    fn a_pick_is_as_likely_as_its_weight() {
        let mut rng = seeded(7);
        let mut picked = [0; 2];
        for _ in 0..11_000 {
            picked[weighted_pick(&[1.0, 0.1], &mut rng).unwrap()] += 1;
        }
        // About ten to one
        assert!((9_500..=10_500).contains(&picked[0]), "{picked:?}");
        assert_eq!(weighted_pick(&[], &mut rng), None);
    }

    #[test]
    fn an_album_heard_just_now_weighs_a_tenth() {
        let heard = TrackStats {
            plays: 0,
            last_heard: NOW,
        };
        let weeks_ago = TrackStats {
            plays: 0,
            last_heard: NOW - 60 * DAY,
        };
        assert!((weight([heard, weeks_ago].into_iter(), NOW) - FLOOR).abs() < 1e-9);
        assert!((weight([weeks_ago].into_iter(), NOW) - 1.0).abs() < 1e-2);
        assert!((weight(std::iter::empty(), NOW) - 1.0).abs() < 1e-9);
    }
}
