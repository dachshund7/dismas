// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! A date as the tags of a file give it, which is often only a year, or a
//! year and a month, and is written in many ways: "1965", "1965-03-12",
//! "1965-3" (by hand), "2005-00-00" (rippers that know only the year),
//! "1965-03-12T20:00:00" (with a time), or "1937-11-08/1938-03-08" (an
//! interval, for a recording made over several sessions).
//!
//! The library sorts the albums by these dates, and the search finds them,
//! so both read them here: a part that's missing or makes no sense is left
//! out, and the year alone is kept rather than the date dropped.

use std::{cmp::Ordering, fmt};

use crate::utils::cmp_present_first;

// No `Ord`: the order of the sorts, `compare()`, puts a missing month or
// day last in both directions, which no single order of the dates does
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TagDate {
    pub(crate) year: u16,
    // From 1 to 12; never set without the year
    pub(crate) month: Option<u8>,
    // A day of that month; never set without the month
    pub(crate) day: Option<u8>,
}

impl TagDate {
    // The start of the date that `text` begins with, or None when it doesn't
    // begin with a year of four digits. Not the year 0, as the "0000" that
    // some rippers write for no date: it would sort before every date, and
    // GLib has no time in it, so a search couldn't find it
    pub(crate) fn parse(text: &str) -> Option<Self> {
        // The start of an interval
        let text = text.trim().split('/').next().unwrap_or_default();
        let year = text.get(..4)?;
        if !year.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut date = TagDate {
            year: year.parse().ok().filter(|&year: &u16| year > 0)?,
            month: None,
            day: None,
        };
        // A month and a day only after dashes, of one or two digits, which
        // only a time can follow ("12T20:00", or "12 20:00"): a part with
        // anything else after its digits, "3x", is garbage, and the date
        // ends before it. The library's fields keep the dates folded, as
        // "12t20:00", see `FieldParts`, so the "T" is either case
        let Some(rest) = text[4..].strip_prefix('-') else {
            return Some(date);
        };
        let mut parts = rest.split('-');
        let mut number = || {
            let part = parts.next()?;
            let end = part
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(part.len());
            let (digits, after) = part.split_at(end);
            let whole =
                (1..=2).contains(&end) && (after.is_empty() || after.starts_with(['T', 't', ' ']));
            whole.then(|| digits.parse::<u8>().ok()).flatten()
        };
        let Some(month) = number().filter(|m| (1..=12).contains(m)) else {
            return Some(date);
        };
        date.month = Some(month);
        date.day = number().filter(|d| (1..=days_in(date.year, month)).contains(d));
        Some(date)
    }

    // The text the library keeps the date as, at a fixed width with "~~"
    // for a missing month or day: "1965-03-12", "1965-03-~~", "1965-~~-~~".
    // Its order is the order of `compare()` from the earliest, which the
    // library takes the earliest of an album's tracks in with MIN(): "~"
    // comes after the digits, so a date with only a year goes after the
    // others of that year. It isn't a digit, so it can't be read as a month
    pub(crate) fn sort_text(self) -> String {
        let part = |n: Option<u8>| n.map_or_else(|| "~~".to_string(), |n| format!("{n:02}"));
        format!("{:04}-{}-{}", self.year, part(self.month), part(self.day))
    }

    // The date that `sort_text()` wrote
    pub(crate) fn from_sort_text(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let year = parts.next()?.parse().ok()?;
        let mut part = || parts.next().and_then(|part| part.parse().ok());
        let month = part();
        let day = month.and_then(|_| part());
        Some(TagDate { year, month, day })
    }
}

// Written as the parts it has, "1965", "1965-03" or "1965-03-12", as a
// search writes a date: the search's `period()` takes only a date that
// reads back as it's written. The library keeps the dates as `sort_text()`
impl fmt::Display for TagDate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}", self.year)?;
        if let Some(month) = self.month {
            write!(f, "-{month:02}")?;
            if let Some(day) = self.day {
                write!(f, "-{day:02}")?;
            }
        }
        Ok(())
    }
}

// Compares two dates in the given direction, by their years, then their
// months and then their days, each missing one last either way: a date with
// only a year goes after the others of that year, as a missing date goes
// after the others
pub(crate) fn compare(a: Option<TagDate>, b: Option<TagDate>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => cmp_present_first(Some(a.year), Some(b.year), descending)
            .then_with(|| cmp_present_first(a.month, b.month, descending))
            .then_with(|| cmp_present_first(a.day, b.day, descending)),
        // A missing date last either way
        _ => a.is_none().cmp(&b.is_none()),
    }
}

// A time from one date to another, as "1726/1731", when Bach wrote his
// six partitas, or a single date, "1791", which spans itself: each end
// covers its year, month or day, as far as it's known
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct DateSpan {
    pub(crate) start: TagDate,
    pub(crate) end: TagDate,
}

impl DateSpan {
    // The span `text` writes, each end read as `TagDate::parse` reads a
    // date: an end that can't be read is the other one, as in "1791/", and
    // ends the wrong way round are put the right way. None if neither end
    // can be read. The search reads the tags' dates with it too, see
    // `search_query::tagged_span()`, so that it finds the dates shown
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (start, end) = match text.split_once('/') {
            Some((start, end)) => (TagDate::parse(start), TagDate::parse(end)),
            None => (TagDate::parse(text), None),
        };
        let (start, end) = match (start, end) {
            (Some(start), Some(end)) => (start, end),
            (Some(date), None) | (None, Some(date)) => (date, date),
            (None, None) => return None,
        };
        Some(if last_day(end) < first_day(start) {
            DateSpan {
                start: end,
                end: start,
            }
        } else {
            DateSpan { start, end }
        })
    }

    // Where it goes among others, from the earliest: by its start, then
    // by its end, as a work composed in 1721 comes before one composed
    // from 1721 to 1723
    pub(crate) fn order(self) -> impl Ord {
        (first_day(self.start), last_day(self.end))
    }

    // The span that covers both, from the earlier start to the later end:
    // "1726" starts before "1726-03" and ends after it. Of two that start
    // or end on the same day, the one that says less goes: "1726" and
    // "1726-01" start on the same day, and their span is "1726", whichever
    // comes first, as the order of a work's credits is no order of dates
    pub(crate) fn union(self, other: Self) -> Self {
        let starts = |date: TagDate| (first_day(date), date.month.is_some(), date.day.is_some());
        let ends = |date: TagDate| (last_day(date), date.month.is_none(), date.day.is_none());
        DateSpan {
            start: if starts(other.start) < starts(self.start) {
                other.start
            } else {
                self.start
            },
            end: if ends(other.end) > ends(self.end) {
                other.end
            } else {
                self.end
            },
        }
    }
}

// The first day a date covers, as a key of a sort, which needn't be a day
// of the calendar
fn first_day(date: TagDate) -> (u16, u8, u8) {
    (date.year, date.month.unwrap_or(1), date.day.unwrap_or(1))
}

// The last day a date covers, as a key of a sort, which needn't be a day of
// the calendar: a month's is after its days
fn last_day(date: TagDate) -> (u16, u8, u8) {
    (
        date.year,
        date.month.unwrap_or(12),
        date.day.unwrap_or(u8::MAX),
    )
}

// Written as the tags write it, "1726/1731", or "1791" for a single date,
// which the search reads back
impl fmt::Display for DateSpan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.start == self.end {
            write!(f, "{}", self.start)
        } else {
            write!(f, "{}/{}", self.start, self.end)
        }
    }
}

// A date as a key of a sort from the earliest, see `compare()`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Earliest(pub(crate) Option<TagDate>);

impl Ord for Earliest {
    fn cmp(&self, other: &Self) -> Ordering {
        compare(self.0, other.0, false)
    }
}

impl PartialOrd for Earliest {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

// The dates of a track as its tags have them, see
// `TrackCredits::tag_dates()`, which the dates it's sorted by come from,
// see `sort_dates()`
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TagDates {
    // The release date under a tag of its own, which few taggers write,
    // see `TrackCredits::released_date()`
    pub(crate) release: Option<TagDate>,
    // The Date tag
    pub(crate) date: Option<TagDate>,
    pub(crate) original: Option<TagDate>,
    pub(crate) recorded: Option<TagDate>,
}

// One of the dates of `TagDates`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateSource {
    Release,
    Date,
    Original,
    Recorded,
}

// The dates the albums and the tracks of a playlist can be sorted by: each
// is the date its search finds, `released:`, `original:` or `recorded:`,
// or else the others along `chain()`, as most libraries have only the Date
// tag, so that a track, or an album, has all three or none. The searches
// don't go on to the other dates, except `year:`, which is Recorded's
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SortDates {
    // For the Released sort
    pub(crate) date: Option<TagDate>,
    pub(crate) original: Option<TagDate>,
    pub(crate) recorded: Option<TagDate>,
}

// One of the dates of `SortDates`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DateKind {
    Released,
    OriginalRelease,
    Recorded,
}

// The dates a sort goes by, in the order it takes them: its own, then the
// others. Past its own, the Date tag comes before the release date: a
// file that has both most often has the year the music came out in the
// Date tag, and the reissue's in the release date. The library's SQL
// follows the same order, see `library::earliest_sql()`
pub(crate) fn chain(kind: DateKind) -> [DateSource; 4] {
    use DateSource::{Date, Original, Recorded, Release};
    match kind {
        DateKind::Released => [Release, Date, Original, Recorded],
        DateKind::OriginalRelease => [Original, Date, Release, Recorded],
        DateKind::Recorded => [Recorded, Original, Date, Release],
    }
}

impl TagDates {
    pub(crate) fn get(self, source: DateSource) -> Option<TagDate> {
        match source {
            DateSource::Release => self.release,
            DateSource::Date => self.date,
            DateSource::Original => self.original,
            DateSource::Recorded => self.recorded,
        }
    }

    // The date of `kind` of some tracks together, as of an album: the
    // earliest they have under the kind's own tag, or else under the next
    // tag of `chain()` that any of them has. A track that lacks a tag the
    // others have doesn't count with another of its dates, which could be
    // earlier, as the original date of a reissue is
    pub(crate) fn earliest(dates: &[TagDates], kind: DateKind) -> Option<TagDate> {
        chain(kind).into_iter().find_map(|source| {
            dates
                .iter()
                .filter_map(|dates| dates.get(source))
                .map(|date| Earliest(Some(date)))
                .min()
                .and_then(|earliest| earliest.0)
        })
    }

    // The dates one track on its own is sorted by; the sorts take an
    // album's tracks together, see `SortDates::of()`
    #[cfg(test)]
    pub(crate) fn sort_dates(self) -> SortDates {
        SortDates::of(&[self])
    }

    // The release date, the Date tag, the original date and the recording
    // date, "" for none
    #[cfg(test)]
    pub(crate) fn parse(release: &str, date: &str, original: &str, recorded: &str) -> Self {
        Self {
            release: TagDate::parse(release),
            date: TagDate::parse(date),
            original: TagDate::parse(original),
            recorded: TagDate::parse(recorded),
        }
    }
}

impl SortDates {
    // The dates some tracks together are sorted by, as an album's, see
    // `TagDates::earliest()`
    pub(crate) fn of(dates: &[TagDates]) -> Self {
        let date = |kind| TagDates::earliest(dates, kind);
        SortDates {
            date: date(DateKind::Released),
            original: date(DateKind::OriginalRelease),
            recorded: date(DateKind::Recorded),
        }
    }

    pub(crate) fn get(self, kind: DateKind) -> Option<TagDate> {
        match kind {
            DateKind::Released => self.date,
            DateKind::OriginalRelease => self.original,
            DateKind::Recorded => self.recorded,
        }
    }

    // The release's date, the original release's and the recording's, ""
    // for none
    #[cfg(test)]
    pub(crate) fn parse(date: &str, original: &str, recorded: &str) -> Self {
        Self {
            date: TagDate::parse(date),
            original: TagDate::parse(original),
            recorded: TagDate::parse(recorded),
        }
    }
}

// The number of days of a month
pub(crate) fn days_in(year: u16, month: u8) -> u8 {
    match month {
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Option<String> {
        TagDate::parse(text).map(|date| date.to_string())
    }

    #[test]
    fn spans_read_their_ends_and_join_others() {
        let span = |text| DateSpan::parse(text).map(|span| span.to_string());
        assert_eq!(span("1726/1731").as_deref(), Some("1726/1731"));
        assert_eq!(span("1791").as_deref(), Some("1791"));
        assert_eq!(span("1791/").as_deref(), Some("1791"));
        assert_eq!(span("x/1791").as_deref(), Some("1791"));
        assert_eq!(span("1731/1726").as_deref(), Some("1726/1731"));
        assert_eq!(span("1726/1726-03").as_deref(), Some("1726/1726-03"));
        assert_eq!(span(""), None);
        assert_eq!(span("x/y"), None);

        let union = |a, b| {
            let (a, b) = (DateSpan::parse(a).unwrap(), DateSpan::parse(b).unwrap());
            a.union(b).to_string()
        };
        assert_eq!(union("1726/1731", "1791"), "1726/1791");
        // A year covers its months, before and after them
        assert_eq!(union("1726-03", "1726"), "1726");
        assert_eq!(union("1726-03/1727", "1726-01"), "1726-01/1727");
        // Whichever comes first, of two that start or end on one day
        for (a, b, both) in [
            ("1726-01", "1726", "1726"),
            ("1726-12", "1726", "1726"),
            ("1726-03-01", "1726-03", "1726-03"),
            ("1726-01/1727", "1726/1726-05", "1726/1727"),
        ] {
            assert_eq!(union(a, b), both, "{a} and {b}");
            assert_eq!(union(b, a), both, "{b} and {a}");
        }

        let mut spans = ["1726/1731", "1721/1723", "1721", "1726-03", "1720-12"]
            .map(|text| DateSpan::parse(text).unwrap());
        spans.sort_by_key(|span| span.order());
        assert_eq!(
            spans.map(|span| span.to_string()),
            ["1720-12", "1721", "1721/1723", "1726/1731", "1726-03"]
        );
    }

    #[test]
    fn dates_keep_the_parts_they_have() {
        assert_eq!(read("1965").as_deref(), Some("1965"));
        assert_eq!(read("1965-03").as_deref(), Some("1965-03"));
        assert_eq!(read("1965-03-12").as_deref(), Some("1965-03-12"));
        assert_eq!(read(" 1965-03-12 ").as_deref(), Some("1965-03-12"));
    }

    #[test]
    fn parts_written_by_hand_are_padded() {
        assert_eq!(read("1965-3").as_deref(), Some("1965-03"));
        assert_eq!(read("1965-3-7").as_deref(), Some("1965-03-07"));
    }

    #[test]
    fn parts_that_make_no_sense_leave_the_year() {
        // As rippers that only know the year write it
        assert_eq!(read("2005-00-00").as_deref(), Some("2005"));
        assert_eq!(read("2005-13").as_deref(), Some("2005"));
        assert_eq!(read("2005-03-00").as_deref(), Some("2005-03"));
        assert_eq!(read("2005-02-30").as_deref(), Some("2005-02"));
        assert_eq!(read("2004-02-29").as_deref(), Some("2004-02-29"));
        assert_eq!(read("1900-02-29").as_deref(), Some("1900-02"));
        assert_eq!(read("2000-02-29").as_deref(), Some("2000-02-29"));
        assert_eq!(read("1965-").as_deref(), Some("1965"));
        assert_eq!(read("1965-031").as_deref(), Some("1965"));
        assert_eq!(read("1965 (reissue)").as_deref(), Some("1965"));
        // A part with anything but a time after its digits is garbage
        assert_eq!(read("1965-3x").as_deref(), Some("1965"));
        assert_eq!(read("1965-03-1a").as_deref(), Some("1965-03"));
        assert_eq!(read("1965-03-12Z").as_deref(), Some("1965-03"));
    }

    #[test]
    fn year_zero_is_no_date() {
        assert_eq!(read("0000"), None);
        assert_eq!(read("0000-00-00"), None);
        assert_eq!(read("0000-03-12"), None);
        assert_eq!(read("0001").as_deref(), Some("0001"));
        let earliest = TagDates::earliest(
            &[
                TagDates::parse("", "0000", "", ""),
                TagDates::parse("", "1972", "", ""),
            ],
            DateKind::Released,
        );
        assert_eq!(earliest.map(|date| date.year), Some(1972));
    }

    #[test]
    fn times_and_intervals_give_their_start() {
        assert_eq!(read("1965-03-12T20:00:00").as_deref(), Some("1965-03-12"));
        // As the library's fields keep it, folded
        assert_eq!(read("1965-03-12t20:00:00").as_deref(), Some("1965-03-12"));
        assert_eq!(read("1965-03-12 20:00").as_deref(), Some("1965-03-12"));
        assert_eq!(read("1937-11-08/1938-03-08").as_deref(), Some("1937-11-08"));
        assert_eq!(read("1937-11/1938-03").as_deref(), Some("1937-11"));
        assert_eq!(read("1965/1966").as_deref(), Some("1965"));
    }

    #[test]
    fn without_a_year_there_is_no_date() {
        assert_eq!(read(""), None);
        assert_eq!(read("65"), None);
        assert_eq!(read("196"), None);
        assert_eq!(read("March 1965"), None);
        assert_eq!(read("19x5"), None);
    }

    #[test]
    fn each_chain_starts_with_its_own_tag_and_has_every_tag_once() {
        for (kind, own) in [
            (DateKind::Released, DateSource::Release),
            (DateKind::OriginalRelease, DateSource::Original),
            (DateKind::Recorded, DateSource::Recorded),
        ] {
            let chain = chain(kind);
            assert_eq!(chain[0], own);
            for source in [
                DateSource::Release,
                DateSource::Date,
                DateSource::Original,
                DateSource::Recorded,
            ] {
                assert_eq!(chain.iter().filter(|s| **s == source).count(), 1);
            }
        }
    }

    #[test]
    fn the_earliest_of_tracks_takes_a_kind_from_the_tracks_that_have_it() {
        // A reissue whose tracks have the reissue's Date tag and the
        // original date, but one lacks the Date tag
        let dated = TagDates::parse("", "2015", "1965", "");
        let undated = TagDates::parse("", "", "1965", "");
        let text = |date: Option<TagDate>| date.map(|date| date.to_string());
        let tracks = [dated, undated, dated];
        assert_eq!(
            text(TagDates::earliest(&tracks, DateKind::Released)).as_deref(),
            Some("2015")
        );
        assert_eq!(
            text(TagDates::earliest(&tracks, DateKind::OriginalRelease)).as_deref(),
            Some("1965")
        );
        // With no recording date on any track, Recorded goes on to the
        // original date; one track alone does the same
        assert_eq!(
            text(TagDates::earliest(&tracks, DateKind::Recorded)).as_deref(),
            Some("1965")
        );
        assert_eq!(text(undated.sort_dates().date).as_deref(), Some("1965"));
        // The earliest in the order of the sorts: a date with only a year
        // after the months of its year
        let tracks = [
            TagDates::parse("", "1965", "", ""),
            TagDates::parse("", "1965-11", "", ""),
        ];
        assert_eq!(
            text(TagDates::earliest(&tracks, DateKind::Released)).as_deref(),
            Some("1965-11")
        );
        assert_eq!(TagDates::earliest(&[], DateKind::Released), None);
    }

    #[test]
    fn the_sort_text_has_a_fixed_width_and_reads_back() {
        for (text, sort_text) in [
            ("1965-03-12", "1965-03-12"),
            ("1965-03", "1965-03-~~"),
            ("1965", "1965-~~-~~"),
        ] {
            let date = TagDate::parse(text).unwrap();
            assert_eq!(date.sort_text(), sort_text);
            assert_eq!(TagDate::from_sort_text(sort_text), Some(date));
        }
    }

    #[test]
    fn the_sort_text_sorts_as_the_sorts_do() {
        let texts = [
            "1965-11",
            "1966",
            "1965",
            "1965-03-12",
            "1965-03",
            "1964-12-31",
        ];
        let mut by_text = texts.map(|text| TagDate::parse(text).unwrap());
        let mut by_dates = by_text;
        by_text.sort_by_key(|date| date.sort_text());
        by_dates.sort_by_key(|date| Earliest(Some(*date)));
        assert_eq!(by_text, by_dates);
        assert_eq!(
            by_text.map(|date| date.to_string()),
            [
                "1964-12-31",
                "1965-03-12",
                "1965-03",
                "1965-11",
                "1965",
                "1966"
            ]
        );
    }
}
