// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the queue's sort reads of each track, kept by the library, so that
//! a smart playlist's rule can sort the library's tracks as the Sort menu
//! sorts the queue's. The scan makes each entry from the tags with the
//! function the queue makes its own with, `sort::Entry::new()`, and keeps
//! it in the `sort_*` columns, and in the path, the disc and track numbers
//! and the dates, which are the entry's too (`TrackTags::from_tag()`). The
//! library's other columns can't stand in: they keep the album artist's
//! sort name, the first artist only, a folder's name as the album of a
//! track without one, and the works told apart as the Works page does

use super::*;

// The columns an entry is read from, in the order `entry()` reads them
#[allow(
    dead_code,
    reason = "a smart playlist's rule will sort the library's tracks by them"
)]
pub(super) const COLUMNS: &str = "path, disc, track, release_sort_date, date_tag_sort_date, \
     original_sort_date, recorded_sort_date, sort_album, sort_shown_album, sort_album_artist, \
     sort_release, sort_artist, sort_artist_sort, sort_composers, sort_work_key, \
     sort_work_name, sort_work_title, sort_heading";

// The entry of a track, from the columns of `COLUMNS`, the first of which
// is at `first` in the row
#[allow(
    dead_code,
    reason = "a smart playlist's rule will sort the library's tracks by them"
)]
pub(super) fn entry(row: &rusqlite::Row, first: usize) -> rusqlite::Result<SortEntry> {
    let text = |i: usize| row.get::<_, Option<String>>(first + i);
    let date = |i: usize| -> rusqlite::Result<Option<TagDate>> {
        Ok(text(i)?.as_deref().and_then(TagDate::from_sort_text))
    };
    let path = path_from_bytes(row.get(first)?);
    Ok(SortEntry {
        continues_work: false,
        disc: row.get(first + 1)?,
        track: row.get(first + 2)?,
        tag_dates: TagDates {
            release: date(3)?,
            date: date(4)?,
            original: date(5)?,
            recorded: date(6)?,
        },
        album: text(7)?,
        shown_album: text(8)?.unwrap_or_default(),
        album_artist: text(9)?,
        release: text(10)?,
        artist: text(11)?,
        artist_sort: text(12)?,
        composers: composers(text(13)?.as_deref()),
        work_key: text(14)?.unwrap_or_default(),
        work_name: text(15)?.unwrap_or_default(),
        work_title: text(16)?,
        heading: text(17)?.unwrap_or_default(),
        folder: entry_folder(&path),
        path,
    })
}

// The composers as the library keeps them, a list of each one's key, name
// and sort name in JSON, so that every name comes back as it was; none for
// a track without composers
pub(super) fn composers_text(composers: &[WorkComposer]) -> Option<String> {
    if composers.is_empty() {
        return None;
    }
    let lists: Vec<[&str; 3]> = composers
        .iter()
        .map(|composer| [&*composer.key, &*composer.name, &*composer.sort])
        .collect();
    serde_json::to_string(&lists).ok()
}

// The composers that `composers_text()` wrote
fn composers(text: Option<&str>) -> Vec<WorkComposer> {
    text.and_then(|text| serde_json::from_str::<Vec<[String; 3]>>(text).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|[key, name, sort]| WorkComposer { key, name, sort })
        .collect()
}
