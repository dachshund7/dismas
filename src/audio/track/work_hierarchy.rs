// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tag of the Work Hierarchy plugin for MusicBrainz Picard, which
//! names the work a track performs and its movement

use super::*;
use crate::tag_date::DateSpan;

// A work in a path of the "WORK_HIERARCHY" tag, from the top-level work
// down to the one the track performs
struct PathWork<'a> {
    id: &'a str,
    // The full title, e.g. "Ouvertüre nach französischer Art h-Moll, BWV
    // 831: V. Passepied I"
    title: &'a str,
    // The title without the parent's, or a number matching the position,
    // e.g. "Passepied I"
    name: &'a str,
    // The number the plugin gives it: its position in the parent work, or
    // else the number its title starts with
    number: Option<u32>,
    // Its position in the parent work, which the number can leave out, as
    // for the acts of an opera
    position: Option<u32>,
    // The number the plugin removed from the title to give the name, as the
    // title writes it, e.g. "V"
    numeral: Option<&'a str>,
    // The names of those it credits with its music, see
    // `HierarchyWork::music_credits()`; `None` if the plugin didn't record
    // them
    composers: Option<Vec<&'a str>>,
    // The title of the first collection it's in, e.g. a song cycle that
    // MusicBrainz doesn't link it to as a part
    collection: Option<&'a str>,
    // For the work the track performs, when the track has only part of it,
    // the name the recording's title gives that part, e.g. "Ia. Overture –
    // Adagio" for the Ouverture of the Royal Fireworks, which MusicBrainz
    // links all the tracks of the overture to
    excerpt: Option<&'a str>,
}

impl PathWork<'_> {
    // The name to show, the part's if the track has only part of the work
    fn shown_name(&self) -> &str {
        self.excerpt.unwrap_or(self.name)
    }

    // Whether the name to show has a number of its own, which is the one
    // people know: "no. 22. Chorus" is the first number of Part II of
    // Messiah. A recording's title can number a part without a dot, as in
    // "3 Sarabande"
    fn has_own_number(&self) -> bool {
        let name = self.shown_name();
        is_numbered(name)
            || (self.excerpt.is_some() && name.starts_with(|c: char| c.is_ascii_digit()))
    }

    // The name to show with the number in front, unless it has its own
    fn numbered_name(&self) -> String {
        match self.number {
            Some(n) if !self.has_own_number() => format!("{n}. {}", self.shown_name()),
            _ => self.shown_name().to_string(),
        }
    }

    // The name of a level above the movement, with the number its title
    // gives it, e.g. "III. Sequentia"
    fn level_name(&self) -> String {
        match self.numeral {
            Some(numeral) => format!("{numeral}. {}", self.name),
            None => self.name.to_string(),
        }
    }
}

// The work and the movement to display, from the "WORK_HIERARCHY" tag
#[derive(Debug, PartialEq)]
pub(super) struct WorkLabels {
    // The name of the work, e.g. "Prelude and Fugue no. 1 in C major, BWV
    // 846"
    pub(super) work: String,
    // Its full title, with the works it's part of, e.g. "The Well-Tempered
    // Clavier, Book I: Prelude and Fugue no. 1 in C major, BWV 846"
    pub(super) title: String,
    // None if the track performs the whole work
    pub(super) movement: Option<MovementName>,
    // Those credited with the music of the work, its composers and its
    // writers, or else of the nearest work above it with some; empty if
    // none has any
    pub(super) composers: Vec<String>,
    // The MusicBrainz id of the work, which tells its recordings apart from
    // those of other works across albums, whatever their tags call it
    pub(super) id: String,
    // The work it's part of, e.g. "The Well-Tempered Clavier, Book I" for
    // a Prelude and Fugue, or else the collection it's in
    pub(super) collection: Option<String>,
    // The positions of the movement in the levels below the work, e.g.
    // [1, 3, 3] for the third part of the third section of the first part;
    // `None` if the track performs the whole work, and empty if a level
    // has none
    pub(super) order: Option<Vec<u32>>,
    // The work it arranges, if it's an arrangement
    pub(super) arrangement: Option<Arrangement>,
    // The MusicBrainz ids of the parts of the work the track performs, at
    // every level below the work, e.g. the Chaconne of a partita, which an
    // arrangement of a single movement can arrange
    pub(super) part_ids: Vec<String>,
}

// The work and movement tags, which the plugin writes with the
// "WORK_HIERARCHY" tag, and which say whether it named a section of the
// work, see `WorkHierarchy::labels()`
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct WorkTags<'a> {
    pub(super) work: Option<&'a str>,
    pub(super) movement: Option<&'a str>,
}

// A work that MusicBrainz has as an arrangement of another, which the "Work
// Hierarchy" plugin records from its version 0.5. It's a work of its own,
// often with the title of the work it arranges, e.g. the "catch-all for
// arrangements" of a partita, which a recording of its Chaconne on the
// lute is linked to
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Arrangement {
    // The title of the work it arranges
    pub(crate) of: String,
    // The MusicBrainz id of the work it arranges, which finds that work in
    // the library
    pub(crate) of_id: Option<String>,
    // What MusicBrainz says it is, e.g. "for two pianos, Busoni"; `None`
    // for the catch-all for the arrangements of a work, or without a word
    pub(crate) label: Option<String>,
}

impl Arrangement {
    // What it's shown as after its name: what it is, or that it's an
    // arrangement
    pub(crate) fn shown(&self) -> String {
        self.label
            .clone()
            .unwrap_or_else(|| crate::i18n::i18n("arrangement"))
    }
}

// Each of the texts once, but those blank, as many as a track's credits
// can be
fn distinct<'a>(texts: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    texts
        .filter(|text| !text.trim().is_empty())
        .unique()
        .take(credits::MAX_CREDITS)
}

// Whether the disambiguation of a work marks the work MusicBrainz keeps for
// the arrangements of another that have no work of their own, which
// editors spell "catch-all for arrangements", "catch all" or with other
// hyphens, as the plugin finds it
fn is_catch_all(disambiguation: &str) -> bool {
    let text = disambiguation
        .chars()
        .map(|c| {
            if c == '-' || ('\u{2010}'..='\u{2015}').contains(&c) {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .to_lowercase();
    let text = text.split_whitespace().join(" ");
    text.contains("catch all") && text.contains("arrangement")
}

// The JSON of the "WORK_HIERARCHY" tag, written by the "Work Hierarchy"
// plugin of MusicBrainz Picard: a segment for each work the track performs,
// each with the path from the top-level work down to it. The fields the
// code below needs are optional, as tags from older versions of the plugin
// lack some
#[derive(Debug, Deserialize)]
pub(super) struct WorkHierarchy {
    version: u64,
    #[serde(deserialize_with = "at_most::<MAX_SEGMENTS, _, _>")]
    segments: Vec<HierarchySegment>,
}

// The largest tag read. The plugin writes a few kilobytes, while one of
// lofty's 16 MiB would take a hundred times its size once parsed, as every
// field of a work is optional: `{},` is 3 bytes of JSON and a work of 320
const MAX_HIERARCHY_SIZE: usize = 1024 * 1024;
// The most segments, works in a path, and items in each of a work's lists
// that are kept, the rest being read past, see `at_most()`: a track
// performs a work or a few, a path goes down a few levels, and the lists
// are of names, as a work's aliases in several languages
const MAX_SEGMENTS: usize = 32;
const MAX_PATH_LEN: usize = 32;
const MAX_LIST_LEN: usize = 256;
const _: () = assert!(MAX_LIST_LEN <= credits::MAX_CREDITS);

#[derive(Debug, Deserialize)]
struct HierarchySegment {
    #[serde(deserialize_with = "at_most::<MAX_PATH_LEN, _, _>")]
    path: Vec<HierarchyWork>,
    // The work of the path that the plugin picked; tags from older
    // versions of the plugin don't have it
    #[serde(default, deserialize_with = "lenient_number")]
    work_index: Option<u64>,
    // The name the recording's title gives the part of the work the track
    // has, when it has only part of it
    excerpt: Option<String>,
    // How MusicBrainz links the recording to the work, e.g. "live" or
    // "partial"
    #[serde(default, deserialize_with = "at_most::<MAX_LIST_LEN, _, _>")]
    attributes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct HierarchyWork {
    id: Option<String>,
    title: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "lenient_number")]
    number: Option<u64>,
    numeral: Option<String>,
    // Its MusicBrainz type, e.g. "Cantata" or "Aria"
    #[serde(rename = "type")]
    work_type: Option<String>,
    #[serde(default, deserialize_with = "lenient_number")]
    position: Option<u64>,
    // `None` if the plugin didn't record them
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    composers: Option<Vec<HierarchyArtist>>,
    // Its writers, whom MusicBrainz credits with the words and the music
    // together, as many songs have instead of composers, from version 0.7
    // of the plugin; `None` if it didn't record them
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    writers: Option<Vec<HierarchyArtist>>,
    // Those credited with arranging it, as arranger, orchestrator or vocal
    // arranger, from version 0.7 of the plugin; `None` if it didn't record
    // them
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    arrangers: Option<Vec<HierarchyArtist>>,
    // How MusicBrainz links the work to its parent, e.g. "act"
    #[serde(default, deserialize_with = "at_most::<MAX_LIST_LEN, _, _>")]
    part_attributes: Vec<String>,
    // The collections MusicBrainz puts the work in, without making it a
    // part of them
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    collections: Option<Vec<HierarchyLink>>,
    // What tells it from works with the same title, e.g. "for two pianos,
    // Busoni"
    disambiguation: Option<String>,
    // The work it arranges, if it's an arrangement
    arrangement_of: Option<HierarchyLink>,
    // Its other names, in any language, e.g. "Trout Quintet" for
    // "Quintett A-Dur, D. 667 „Forellenquintett“", from version 0.6 of the
    // plugin; null when it didn't look them up
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    aliases: Option<Vec<String>>,
    // Its keys, in English whatever the language of its title, e.g. "B
    // minor" for "Ouvertüre nach französischer Art h-Moll, BWV 831", from
    // version 0.7 of the plugin; null when it didn't look them up
    #[serde(default, deserialize_with = "some_at_most::<MAX_LIST_LEN, _, _>")]
    keys: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct HierarchyLink {
    id: Option<String>,
    title: Option<String>,
}

// A composer, a writer or an arranger of a work
#[derive(Debug, Deserialize)]
struct HierarchyArtist {
    id: Option<String>,
    name: Option<String>,
    // When they wrote or arranged the work, as MusicBrainz dates the
    // credit, e.g. "1726/1731", from version 0.7 of the plugin
    #[serde(default, deserialize_with = "lenient_text")]
    date: Option<String>,
}

// The first `N` items of a list, the others being read past without being
// kept, so that a list of any length takes the room of `N` items
fn at_most<'de, const N: usize, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct FirstItems<const N: usize, T>(std::marker::PhantomData<T>);

    impl<'de, const N: usize, T: Deserialize<'de>> serde::de::Visitor<'de> for FirstItems<N, T> {
        type Value = Vec<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a list")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while items.len() < N {
                match seq.next_element()? {
                    Some(item) => items.push(item),
                    None => return Ok(items),
                }
            }
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(items)
        }
    }

    deserializer.deserialize_seq(FirstItems::<N, T>(std::marker::PhantomData))
}

// The same for a list that can be null
fn some_at_most<'de, const N: usize, D, T>(deserializer: D) -> Result<Option<Vec<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct List<const N: usize, T>(Vec<T>);

    impl<'de, const N: usize, T: Deserialize<'de>> Deserialize<'de> for List<N, T> {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            at_most::<N, _, _>(deserializer).map(List)
        }
    }

    Ok(Option::<List<N, T>>::deserialize(deserializer)?.map(|list| list.0))
}

// A number, or none if the field holds anything else, as one odd field
// shouldn't make the whole tag unreadable
fn lenient_number<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<u64>, D::Error> {
    Ok(serde_json::Value::deserialize(deserializer)?.as_u64())
}

// A text, or none if the field holds anything else, as one odd field
// shouldn't make the whole tag unreadable
fn lenient_text<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::String(text) => Some(text),
        _ => None,
    })
}

impl HierarchyWork {
    fn arrangement(&self) -> Option<Arrangement> {
        let link = self.arrangement_of.as_ref()?;
        Some(Arrangement {
            of: link.title.clone()?,
            of_id: link.id.clone().filter(|id| is_mbid(id)),
            label: self.arrangement_label().map(ToString::to_string),
        })
    }

    // What an arrangement is, from its disambiguation, unless that's only
    // the catch-all for the arrangements of a work
    fn arrangement_label(&self) -> Option<&str> {
        self.arrangement_of.as_ref()?;
        self.disambiguation
            .as_deref()
            .map(str::trim)
            .filter(|label| !label.is_empty() && !is_catch_all(label))
    }

    // Those it credits with its music: its composers, and its writers, e.g.
    // the five members of Radiohead for "High and Dry", which has no
    // composers. A work that has neither, as a part whose composer
    // MusicBrainz links only to its parent, is by those of the nearest work
    // above it that has either, as the plugin reads them: a verse of a song
    // by its writer is the writer's, not the composer's of the musical the
    // song is in. `None` if the plugin didn't record the composers; tags
    // written before it recorded the writers give only the composers
    fn music_credits(&self) -> Option<Vec<&HierarchyArtist>> {
        let composers = self.composers.as_ref()?;
        Some(
            composers
                .iter()
                .chain(self.writers.iter().flatten())
                .take(credits::MAX_CREDITS)
                .collect(),
        )
    }

    // When its music was written: the span of the dates of the credits for
    // it, see `music_credits()`; none if none of them is dated
    fn composed(&self) -> Option<DateSpan> {
        self.music_credits()?
            .into_iter()
            .filter_map(|artist| DateSpan::parse(artist.date.as_deref()?))
            .reduce(DateSpan::union)
    }

    // Whether MusicBrainz links the work to its parent as an act
    fn is_act(&self) -> bool {
        self.part_attributes
            .iter()
            .any(|attribute| attribute == "act")
    }
}

impl WorkHierarchy {
    // The tag, if it's a version this reads, and isn't too large, see
    // `MAX_HIERARCHY_SIZE`
    pub(super) fn parse(json: &str) -> Option<Self> {
        if json.len() > MAX_HIERARCHY_SIZE {
            warn!("Skipping a WORK_HIERARCHY tag of {} bytes", json.len());
            return None;
        }
        match serde_json::from_str::<Self>(json) {
            Ok(hierarchy) => (hierarchy.version == 1).then_some(hierarchy),
            Err(e) => {
                // Which can quote a value of the tag, of any length
                let e = e.to_string();
                warn!(
                    "Invalid WORK_HIERARCHY tag: {}",
                    search::text_start(&e, 200)
                );
                None
            }
        }
    }

    // The work and the movement to display. The plugin picks the work in
    // each path (`work_index`): the top-level one, or a part of it with a
    // catalogue number of its own, like each Prelude and Fugue of The
    // Well-Tempered Clavier. The movement names the levels below it, or the
    // section of the work the track has, which the work and movement tags
    // (`tags`) say. Returns `None` if the tags should be used instead: if
    // the track performs parts of different works, or a top-level work
    // without parts, which may still be a movement in the tags if
    // MusicBrainz didn't link it to its parent work, or if an older version
    // of the plugin wrote the tag, without the work
    pub(super) fn labels(&self, tags: WorkTags<'_>) -> Option<WorkLabels> {
        let paths = self
            .segments
            .iter()
            .map(|segment| {
                let mut path = segment
                    .path
                    .iter()
                    .map(|work| {
                        Some(PathWork {
                            id: work.id.as_deref().filter(|id| is_mbid(id))?,
                            title: work.title.as_deref()?,
                            name: work.name.as_deref()?,
                            number: work.number.and_then(|n| u32::try_from(n).ok()),
                            position: work.position.and_then(|n| u32::try_from(n).ok()),
                            numeral: work.numeral.as_deref(),
                            // As much of each name as the other tags keep,
                            // see `MAX_NAMES_LEN`, each once, as one who
                            // wrote the music and the words is both a
                            // composer and a writer, see `music_credits()`
                            composers: work.music_credits().map(|artists| {
                                distinct(
                                    artists
                                        .iter()
                                        .filter_map(|artist| artist.name.as_deref())
                                        .map(|name| {
                                            search::text_start(name.trim(), credits::MAX_NAMES_LEN)
                                        }),
                                )
                                .collect()
                            }),
                            collection: work
                                .collections
                                .iter()
                                .flatten()
                                .find_map(|link| link.title.as_deref()),
                            excerpt: None,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                // An act of an opera, and the parts of an act, are numbered
                // in their names, e.g. "Acte I" and "No. 2 « Sur la place »",
                // as in the score. Their place in the work, which MusicBrainz
                // counts with every dialogue and recitative, e.g. "25.
                // Entr’acte", isn't a number anyone uses
                for (i, work) in path.iter_mut().enumerate() {
                    let parent = i.checked_sub(1).map(|parent| &segment.path[parent]);
                    if segment.path[i].is_act() || parent.is_some_and(HierarchyWork::is_act) {
                        work.number = None;
                    }
                }
                path.last_mut()?.excerpt = segment.excerpt.as_deref();
                let work_index = usize::try_from(segment.work_index?).ok()?;
                Some((path, work_index))
            })
            .collect::<Option<Vec<_>>>()?;

        let (first, depth) = paths.first()?;
        let work = first.get(*depth)?;
        // Parts of different works, e.g. the same movement in two catalogues
        if paths
            .iter()
            .any(|(path, index)| index != depth || path.get(*depth).is_none_or(|w| w.id != work.id))
        {
            return None;
        }

        let parts = paths
            .iter()
            .map(|(path, _)| &path[depth + 1..])
            .filter(|parts| !parts.is_empty())
            .collect::<Vec<_>>();
        // A section of a work that MusicBrainz doesn't divide into parts,
        // which the recording's title names when the track has only part of
        // the work, e.g. "II. Grandioso – Recitativo" of Liszt's Sonata in B
        // minor, S. 178. Only when the work and movement tags have the work
        // and the section, as the plugin writes them from its version 0.7:
        // for a movement that MusicBrainz links to a work of its own, "Suite
        // no. 1 in G major, BWV 1007: I. Prélude", which the tag can't tell
        // from such a work, the plugin reads them from the titles instead,
        // and its older versions made a section no movement
        let section = match paths.as_slice() {
            [(path, index)] if index + 1 == path.len() => path[*index].excerpt.filter(|excerpt| {
                tags.work.map(str::trim) == Some(work.title)
                    && tags.movement.map(str::trim) == Some(*excerpt)
            }),
            _ => None,
        };
        // A track of a whole part of a work, e.g. a Prelude and Fugue in one
        // track, has no movement; a top-level work without parts is left to
        // the tags, unless the track has a section of it, which keeps it
        // with the recordings of the work in one track, by the work's id
        if parts.is_empty() && *depth == 0 && section.is_none() {
            return None;
        }
        // MusicBrainz often links the composer to a work but not to its parts
        let composers = first[..=*depth]
            .iter()
            .rev()
            .filter_map(|work| work.composers.as_ref())
            .find(|composers| !composers.is_empty())
            .map_or_default(|composers| composers.iter().map(ToString::to_string).collect());
        let collection = depth
            .checked_sub(1)
            .map(|parent| first[parent].title)
            .or(work.collection)
            .map(ToString::to_string);
        // The place of the first movement, as the tracks of a recording go
        // from one movement to the next; not known for a section, which
        // MusicBrainz doesn't number
        let order = match parts.first() {
            Some(parts) => Some(
                parts
                    .iter()
                    .map(|part| part.position.or(part.number))
                    .collect::<Option<Vec<_>>>()
                    .unwrap_or_default(),
            ),
            None => section.map(|_| Vec::new()),
        };
        let arrangement = self
            .segments
            .first()
            .and_then(|segment| segment.path.get(*depth))
            .and_then(HierarchyWork::arrangement);
        let part_ids = paths
            .iter()
            .flat_map(|(path, _)| &path[depth + 1..])
            .map(|part| part.id)
            .unique()
            .map(ToString::to_string)
            .collect();
        Some(WorkLabels {
            work: work.name.to_string(),
            title: work.title.to_string(),
            movement: if parts.is_empty() {
                section.map(|section| MovementName {
                    levels: None,
                    movement: section.to_string(),
                })
            } else {
                Some(movement_name(&parts))
            },
            composers,
            id: work.id.to_string(),
            collection,
            order,
            arrangement,
            part_ids,
        })
    }

    // The work that the work a track is linked to arranges, if it's an
    // arrangement, as `labels()` leaves such a track to its tags: a whole
    // work in a track, or an arrangement of a single movement, e.g. the
    // catch-all for the arrangements of "Schwanengesang, D. 957: IV.
    // Ständchen", whose title the plugin splits into the work and movement
    // tags. It's the work the plugin picks in every segment, when it's the
    // one the tags give (`work_id`, from MUSICBRAINZ_WORKID), so that the
    // library keeps it for the work it lists the track under. A movement
    // that MusicBrainz doesn't link to its work passes that too, and only
    // an arrangement has a work it arranges
    pub(super) fn linked_work_arrangement(&self, work_id: &str) -> Option<Arrangement> {
        let works = self
            .segments
            .iter()
            .map(|segment| {
                let index = usize::try_from(segment.work_index?).ok()?;
                segment
                    .path
                    .get(index)
                    .filter(|work| work.id.as_deref() == Some(work_id))
            })
            .collect::<Option<Vec<_>>>()?;
        works.first()?.arrangement()
    }

    // The names of all the works in the tag, their other names, and the
    // names of the collections they are in, so that searching finds a track
    // by them, e.g. by "Well-
    // Tempered" for a Prelude and Fugue, or by its English name when its
    // work tag has the original one. Their types are left out, as "Song"
    // would match every song; the field of their types is `form:`, see
    // `forms()`
    pub(super) fn search_names(&self) -> Vec<String> {
        self.segments
            .iter()
            .flat_map(|segment| {
                segment
                    .path
                    .iter()
                    .flat_map(|work| {
                        [
                            work.title.as_deref(),
                            work.name.as_deref(),
                            work.arrangement_label(),
                        ]
                        .into_iter()
                        .chain(
                            work.collections
                                .iter()
                                .flatten()
                                .map(|link| link.title.as_deref()),
                        )
                        .chain(
                            work.aliases
                                .iter()
                                .flatten()
                                .map(|alias| Some(alias.as_str())),
                        )
                    })
                    .chain([segment.excerpt.as_deref()])
            })
            .flatten()
            .unique()
            .take(credits::MAX_CREDITS)
            .map(ToString::to_string)
            .collect()
    }

    // The MusicBrainz types of the works a track performs and of the works
    // they're part of, e.g. "Cantata" and "Aria", so that a search finds the
    // movements of a cantata, and an aria of any work
    pub(super) fn forms(&self) -> Vec<String> {
        distinct(
            self.every_work()
                .filter_map(|work| work.work_type.as_deref()),
        )
        .map(ToString::to_string)
        .collect()
    }

    // The keys of the works a track performs and of the works they're part
    // of, e.g. "B minor", so that a search finds a work in a key whatever
    // its title calls it, as "h-Moll", and a movement in another key than
    // its work's by either
    pub(super) fn keys(&self) -> Vec<String> {
        distinct(
            self.every_work()
                .flat_map(|work| work.keys.iter().flatten().map(String::as_str)),
        )
        .map(ToString::to_string)
        .collect()
    }

    // The names of those who arranged the works a track performs, or the
    // works they're part of, each once: Picard's arranger tag names those
    // of the works performed, but not those of an arrangement whose
    // movements are, as the orchestrator of a suite
    pub(super) fn arrangers(&self) -> Vec<&str> {
        distinct(
            self.every_work()
                .flat_map(|work| work.arrangers.iter().flatten())
                .filter_map(|arranger| arranger.name.as_deref())
                .map(str::trim),
        )
        .collect()
    }

    // The works a track performs and the works they're part of, in every
    // path, those above repeated
    fn every_work(&self) -> impl Iterator<Item = &HierarchyWork> {
        self.segments.iter().flat_map(|segment| &segment.path)
    }

    // When the works a track performs were composed, a span for each work,
    // the one the plugin picks in a path (`work_index`), as a track can
    // have two works of different times: from the dated credits for its
    // music (`HierarchyWork::composed()`), or else those of the nearest
    // work above it with a dated one, as a Prelude and Fugue of The
    // Well-Tempered Clavier takes the collection's, unlike its composers,
    // which are those of the nearest work that credits any. Or else the
    // span of those of the parts of it the track has, as for Beethoven's
    // Bagatelles, op. 126, which MusicBrainz dates one by one and not as a
    // set. `None` for a work without a date, so that a track of two works
    // with one of them dated isn't taken for a track of that one. A tag
    // without the work, from before the plugin gave dates, has none
    pub(super) fn composed(&self) -> Vec<Option<DateSpan>> {
        // Each work's own or inherited span, and the span of its parts
        let mut works: Vec<(Option<&str>, Option<DateSpan>, Option<DateSpan>)> = Vec::new();
        for segment in &self.segments {
            let Some(index) = segment
                .work_index
                .and_then(|index| usize::try_from(index).ok())
                .filter(|&index| index < segment.path.len())
            else {
                continue;
            };
            let (above, below) = segment.path.split_at(index + 1);
            let work = above.last().and_then(|work| work.id.as_deref());
            let own = above.iter().rev().find_map(HierarchyWork::composed);
            let parts = below
                .iter()
                .filter_map(HierarchyWork::composed)
                .reduce(DateSpan::union);
            // The parts of the same work, over its segments, while works
            // without an id are told apart
            match works
                .iter_mut()
                .find(|(id, _, _)| id.is_some() && *id == work)
            {
                Some((_, _, spans)) => {
                    *spans = (*spans).into_iter().chain(parts).reduce(DateSpan::union);
                }
                None => works.push((work, own, parts)),
            }
        }
        works
            .into_iter()
            .map(|(_, own, parts)| own.or(parts))
            .collect()
    }

    // How MusicBrainz links the recording to the works, e.g. "live" for a
    // live performance, or "partial" for a recording of part of one
    pub(super) fn performance_attributes(&self) -> Vec<String> {
        self.segments
            .iter()
            .flat_map(|segment| &segment.attributes)
            .unique()
            .take(credits::MAX_CREDITS)
            .cloned()
            .collect()
    }

    // The ids of those credited with the music of the works a track
    // performs, the last in each path, see `HierarchyWork::music_credits()`;
    // `None` if the plugin that wrote the tag didn't record them. The tags
    // have no others for the writers, as Picard writes them by name.
    // MusicBrainz often links the composer to a work but not to its parts,
    // so a work that credits no one takes those of its nearest parent that
    // credits some, as the plugin does for the composer tags
    pub(super) fn composer_ids(&self) -> Option<Vec<String>> {
        let mut ids: Vec<String> = Vec::new();
        // Each once, and only as many as a credit has, as they're compared
        // with the ids of the artists
        let mut seen = std::collections::HashSet::new();
        for segment in &self.segments {
            let (last, parents) = segment.path.split_last()?;
            let mut credited = last.music_credits()?;
            if credited.is_empty() {
                // Parents that weren't looked up have no list
                if let Some(parent) = parents
                    .iter()
                    .rev()
                    .filter_map(HierarchyWork::music_credits)
                    .find(|credited| !credited.is_empty())
                {
                    credited = parent;
                }
            }
            for artist in credited {
                let id = artist.id.as_deref().filter(|id| is_mbid(id))?;
                if ids.len() < super::credits::MAX_CREDITS && seen.insert(id) {
                    ids.push(id.to_string());
                }
            }
        }
        Some(ids)
    }
}

// The name of a movement below the top-level work: the levels above it,
// if any, e.g. "Part II", and the movement, e.g. "no. 22. Chorus"
#[derive(Debug, PartialEq)]
pub(super) struct MovementName {
    pub(super) levels: Option<String>,
    pub(super) movement: String,
}

impl MovementName {
    // The full name of the movement, and its levels and its own name when
    // it has levels
    pub(super) fn into_names(self) -> (String, Option<(String, String)>) {
        match self.levels {
            Some(levels) => (
                format!("{levels}: {}", self.movement),
                Some((levels, self.movement)),
            ),
            None => (self.movement, None),
        }
    }
}

// The name of the movements, from the levels below the top-level work of
// each; the levels they share are named once, and the movements of the
// same part are numbered together, e.g. "Atto IV: 1, 4. “Era più calmo?”
// / “Ave Maria”"
fn movement_name(parts: &[&[PathWork]]) -> MovementName {
    let first = parts[0];
    let shared = (0..first.len() - 1)
        .take_while(|&i| {
            parts
                .iter()
                .all(|p| i + 1 < p.len() && p[i].id == first[i].id)
        })
        .count();
    let rest = parts.iter().map(|p| &p[shared..]).collect::<Vec<_>>();

    let movements = if rest.iter().all(|p| p.len() == 1) {
        let works = rest.iter().map(|p| &p[0]).collect::<Vec<_>>();
        let names = works.iter().map(|w| w.shown_name()).join(" / ");
        let numbers = works.iter().map(|w| w.number).collect::<Option<Vec<_>>>();
        match numbers {
            Some(n) if !works.iter().any(|w| w.has_own_number()) => {
                format!("{}. {names}", number_ranges(&n))
            }
            _ => names,
        }
    } else {
        rest.iter()
            .map(|p| {
                let (last, above) = p.split_last().expect("parts are not empty");
                above
                    .iter()
                    .map(PathWork::level_name)
                    .chain([last.numbered_name()])
                    .join(": ")
            })
            .join(" / ")
    };

    MovementName {
        levels: (shared > 0).then(|| first[..shared].iter().map(PathWork::level_name).join(": ")),
        movement: movements,
    }
}

// Whether a name starts with a number, e.g. "no. 22. Chorus", "Nr. 3.
// Tragödie", "LXVII. Diffusa est", "1a. Introduction", "12a Recitativo",
// "IIIa. [Allegro]", "16: Minuet" or "b. Benedictus"
fn is_numbered(name: &str) -> bool {
    let lower = name.to_lowercase();
    let after_no = ["no.", "no ", "nr.", "nr ", "nº", "n°", "№"]
        .iter()
        .find_map(|prefix| lower.strip_prefix(prefix));
    if let Some(rest) = after_no {
        return rest.trim_start().starts_with(|c: char| c.is_ascii_digit());
    }

    let end = name
        .find(|c: char| !c.is_alphanumeric())
        .unwrap_or(name.len());
    let (token, after) = name.split_at(end);
    // A number can have a letter for a part of it, e.g. "12a" or "IIIa"
    let number = token
        .strip_suffix(|c: char| c.is_ascii_lowercase())
        .unwrap_or(token);
    let part = number.len() < token.len();
    if !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()) {
        // Without a dot only with a letter, as "2 Waltzes" is a count
        return after.starts_with(['.', ')', ':']) || (part && after.starts_with(' '));
    }
    let roman = !number.is_empty() && number.chars().all(|c| "IVXLC".contains(c));
    let letter = token.len() == 1 && token.chars().all(|c| c.is_ascii_lowercase());
    // A range of parts, e.g. "IIa-b." for the bars of a movement
    let after = match after.strip_prefix(['-', '–']) {
        Some(rest) if part && roman => rest.trim_start_matches(|c: char| c.is_ascii_lowercase()),
        _ => after,
    };
    (roman || letter) && after.starts_with(['.', ')'])
}

// The numbers as a list where consecutive ones are joined into a range,
// e.g. "5–6" or "1–3, 5"
fn number_ranges(numbers: &[u32]) -> String {
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    for &n in numbers {
        match ranges.last_mut() {
            Some((_, end)) if end.checked_add(1) == Some(n) => *end = n,
            _ => ranges.push((n, n)),
        }
    }

    ranges
        .iter()
        .map(|&(start, end)| {
            if start == end {
                start.to_string()
            } else {
                format!("{start}–{end}")
            }
        })
        .join(", ")
}

#[cfg(test)]
mod tests {
    use lofty::tag::TagType;

    use super::*;
    use crate::library::test_mbid as mbid;

    // The tests name their works, whose ids the hierarchy only takes as
    // MBIDs: each id of a work, or of the one it arranges, that isn't one
    // is taken as the MBID made from it, see `mbid()`
    fn parse(json: &str) -> Option<WorkHierarchy> {
        WorkHierarchy::parse(&with_mbids(json))
    }

    fn with_mbids(json: &str) -> String {
        let Ok(mut value) = serde_json::from_str::<serde_json::Value>(json) else {
            return json.to_string();
        };
        let segments = value.get_mut("segments").and_then(|s| s.as_array_mut());
        for segment in segments.into_iter().flatten() {
            let path = segment.get_mut("path").and_then(|p| p.as_array_mut());
            for work in path.into_iter().flatten() {
                let ids = [
                    work.get("id").cloned(),
                    work.get("arrangement_of")
                        .and_then(|link| link.get("id"))
                        .cloned(),
                ];
                let as_mbid = |id: Option<serde_json::Value>| match id {
                    Some(serde_json::Value::String(id)) if !is_mbid(&id) => Some(mbid(&id)),
                    _ => None,
                };
                let [id, of_id] = ids.map(as_mbid);
                if let Some(id) = id {
                    work["id"] = id.into();
                }
                if let Some(of_id) = of_id {
                    work["arrangement_of"]["id"] = of_id.into();
                }
            }
        }
        value.to_string()
    }

    fn work_hierarchy_labels(json: &str) -> Option<WorkLabels> {
        parse(json)?.labels(WorkTags::default())
    }

    fn work_hierarchy_composer_ids(json: &str) -> Option<Vec<String>> {
        parse(json)?.composer_ids()
    }

    type Work<'a> = (&'a str, &'a str, Option<u32>);

    // A "WORK_HIERARCHY" tag with a segment for each path, given as the
    // id, name and number of each work, the work being the one at
    // `work_index` in each path
    fn hierarchy_at(paths: &[&[Work]], work_index: usize) -> String {
        let segments = paths
            .iter()
            .map(|path| {
                let path = path
                    .iter()
                    .map(|(id, name, number)| {
                        serde_json::json!({
                            "id": id, "title": name, "name": name, "number": number,
                        })
                    })
                    .collect::<Vec<_>>();
                serde_json::json!({ "path": path, "work_index": work_index, "attributes": [] })
            })
            .collect::<Vec<_>>();
        serde_json::json!({ "version": 1, "segments": segments }).to_string()
    }

    fn hierarchy(paths: &[&[Work]]) -> String {
        hierarchy_at(paths, 0)
    }

    fn labels_at(paths: &[&[Work]], work_index: usize) -> Option<(String, String)> {
        work_hierarchy_labels(&hierarchy_at(paths, work_index)).map(|l| {
            let movement = l.movement.map(|m| m.into_names().0);
            (l.work, movement.unwrap_or_default())
        })
    }

    fn labels(paths: &[&[Work]]) -> Option<(String, String)> {
        labels_at(paths, 0)
    }

    fn movement(paths: &[&[Work]]) -> Option<String> {
        labels(paths).map(|(_, movement)| movement)
    }

    // The movement of a "WORK_HIERARCHY" tag
    fn movement_of(json: &serde_json::Value) -> Option<String> {
        work_hierarchy_labels(&json.to_string())
            .and_then(|l| l.movement)
            .map(|m| m.into_names().0)
    }

    const SUITE: Work = ("bwv831", "Ouvertüre, BWV 831", None);

    const MESSIAH: Work = ("messiah", "Messiah, HWV 56", None);

    #[test]
    fn work_hierarchy_numbers_the_movements() {
        assert_eq!(
            labels(&[&[SUITE, ("v", "Passepied I", Some(5))]]),
            Some((
                "Ouvertüre, BWV 831".to_string(),
                "5. Passepied I".to_string()
            ))
        );
        assert_eq!(
            movement(&[
                &[SUITE, ("v", "Passepied I", Some(5))],
                &[SUITE, ("vi", "Passepied II", Some(6))],
            ])
            .as_deref(),
            Some("5–6. Passepied I / Passepied II")
        );
    }

    #[test]
    fn work_hierarchy_numbers_the_levels_as_their_titles_do() {
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 0, "path": [
            { "id": "r", "title": "Requiem, op. 89", "name": "Requiem, op. 89", "number": null },
            { "id": "1", "title": "Requiem, op. 89: I. oddíl", "name": "oddíl",
              "number": 1, "numeral": "I" },
            { "id": "3", "title": "…: III. Sequentia", "name": "Sequentia",
              "number": 3, "numeral": "III" },
            { "id": "q", "title": "…: Quid sum miser", "name": "Quid sum miser", "number": 3 },
        ]}]});
        assert_eq!(
            movement_of(&json).as_deref(),
            Some("I. oddíl: III. Sequentia: 3. Quid sum miser")
        );
    }

    #[test]
    fn work_hierarchy_keeps_the_numbers_of_parts_of_movements() {
        // The third movement of the suite, in three tracks
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 1, "path": [
            { "id": "w", "title": "Water Music, HWV 348–350", "name": "Water Music, HWV 348–350",
              "number": null },
            { "id": "s", "title": "Water Music Suite no. 1 in F major, HWV 348",
              "name": "Water Music Suite no. 1 in F major, HWV 348", "number": 1 },
            { "id": "3", "title": "…: III. Allegro - Andante - Allegro da capo",
              "name": "Allegro - Andante - Allegro da capo", "number": 3, "numeral": "III" },
            { "id": "3a", "title": "…: IIIa. [Allegro]", "name": "IIIa. [Allegro]", "number": 1 },
        ]}]});
        assert_eq!(
            movement_of(&json).as_deref(),
            Some("III. Allegro - Andante - Allegro da capo: IIIa. [Allegro]")
        );
    }

    #[test]
    fn a_part_of_a_movement_is_named_after_its_recording() {
        let movement = |excerpt: Option<&str>| {
            movement_of(&serde_json::json!({ "version": 1, "segments": [{
                "work_index": 0, "attributes": ["partial"], "excerpt": excerpt, "path": [
                    { "id": "hwv351", "title": "Music for the Royal Fireworks, HWV 351",
                      "name": "Music for the Royal Fireworks, HWV 351", "number": null },
                    { "id": "i", "title": "Music for the Royal Fireworks, HWV 351: I. Ouverture",
                      "name": "Ouverture", "number": 1, "numeral": "I" },
                ],
            }]}))
        };
        // An overture in two tracks
        assert_eq!(
            movement(Some("Ia. Overture – Adagio")).as_deref(),
            Some("Ia. Overture – Adagio")
        );
        assert_eq!(
            movement(Some("IIa. Gloria")).as_deref(),
            Some("IIa. Gloria")
        );
        // The number of the movement goes before a part without one
        assert_eq!(movement(Some("Adagio")).as_deref(), Some("1. Adagio"));
        assert_eq!(
            movement(Some("3 Sarabande")).as_deref(),
            Some("3 Sarabande")
        );
        // When the recording's title doesn't name the part
        assert_eq!(movement(None).as_deref(), Some("1. Ouverture"));

        // A number of an opera, in its act
        let json = serde_json::json!({ "version": 1, "segments": [{
            "work_index": 0, "attributes": ["partial"],
            "excerpt": "Air « Prendre le dessin d’un bijou » (Gerald)", "path": [
                { "id": "lakme", "title": "Lakmé", "name": "Lakmé", "number": null },
                { "id": "act1", "title": "Lakmé: Acte I", "name": "Acte I", "number": 1 },
                { "id": "air", "title": "…", "name": "Air « Prendre le dessin d’un bijou »",
                  "number": 8 },
            ],
        }]});
        assert_eq!(
            movement_of(&json).as_deref(),
            Some("Acte I: 8. Air « Prendre le dessin d’un bijou » (Gerald)")
        );
    }

    // The keys of every level, once each, in English whatever the title
    // calls them
    #[test]
    fn keys_are_those_of_the_work_and_its_parts() {
        let json = serde_json::json!({ "version": 1, "segments": [
            { "path": [
                { "id": "bwv831", "keys": ["B minor"] },
                { "id": "v", "keys": [] },
            ] },
            { "path": [
                { "id": "bwv831", "keys": ["B minor"] },
                { "id": "vi", "keys": ["D major", " "] },
            ] },
            // Not looked up
            { "path": [{ "id": "w", "keys": null }, { "id": "x" }] },
        ] });
        assert_eq!(
            parse(&json.to_string()).unwrap().keys(),
            ["B minor", "D major"]
        );
    }

    // When a work was composed: its own dates, or else those of the
    // nearest work above it, or else its parts', and one span for each work
    #[test]
    fn composed_is_the_span_of_each_work() {
        let by = |dates: &[&str]| {
            serde_json::json!(
                dates
                    .iter()
                    .map(|date| serde_json::json!({ "id": A, "name": "A", "date": date }))
                    .collect::<Vec<_>>()
            )
        };
        let work = |id: &str, composers: serde_json::Value| serde_json::json!({ "id": id, "title": id, "name": id, "composers": composers });
        let composed = |segments: serde_json::Value| {
            let json = serde_json::json!({ "version": 1, "segments": segments });
            parse(&json.to_string())
                .unwrap()
                .composed()
                .iter()
                .map(|composed| composed.map(|composed| composed.to_string()))
                .collect::<Vec<_>>()
        };

        // The work's, its composers' together
        assert_eq!(
            composed(serde_json::json!([{ "work_index": 0, "path": [
                work("partitas", by(&["1726/1731", "1730/1735"])),
                work("i", by(&["1726"])),
            ] }])),
            [Some("1726/1735".to_string())]
        );
        // The nearest dated work above it, past one that credits its
        // composer undated
        assert_eq!(
            composed(serde_json::json!([{ "work_index": 2, "path": [
                work("wtc", by(&["1722"])),
                work("book", by(&[""])),
                work("bwv846", by(&[])),
                work("prelude", by(&["1720"])),
            ] }])),
            [Some("1722".to_string())]
        );
        // The parts it has, when none above is dated, over the segments of
        // the work
        assert_eq!(
            composed(serde_json::json!([
                { "work_index": 0, "path": [work("op126", by(&[])), work("1", by(&["1824-02"]))] },
                { "work_index": 0, "path": [work("op126", by(&[])), work("2", by(&["1824-05"]))] },
            ])),
            [Some("1824-02/1824-05".to_string())]
        );
        // A span for each work, or none for one without dates, and nothing
        // for a tag without the work
        assert_eq!(
            composed(serde_json::json!([
                { "work_index": 0, "path": [work("bwv1047", by(&["1721"]))] },
                { "work_index": 0, "path": [work("op61", by(&["1806"]))] },
                { "work_index": 0, "path": [work("undated", by(&[]))] },
                { "path": [work("old", by(&["1800"]))] },
            ])),
            [Some("1721".to_string()), Some("1806".to_string()), None]
        );
        // A date the tag writes as something else is left out, and the
        // rest of the tag still read
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 0, "path": [
            { "id": "w", "title": "W", "name": "W",
              "composers": [{ "id": A, "name": "A", "date": 1791 }] },
            { "id": "p", "title": "W: I. P", "name": "P", "number": 1, "composers": [] },
        ] }] });
        let hierarchy = parse(&json.to_string()).unwrap();
        assert_eq!(hierarchy.composed(), [None]);
        assert_eq!(hierarchy.composer_ids(), Some(vec![A.to_string()]));
    }

    // A track of part of a work that MusicBrainz doesn't divide into parts
    // is the section its title names, which the plugin writes to the
    // movement tag, keeping the work's id
    #[test]
    fn a_section_of_a_work_is_named_after_its_recording() {
        const SONATA: &str = "Piano Sonata in B minor, S. 178";
        const SECTION: &str = "II. Grandioso – Recitativo";
        let hierarchy = |excerpt: &str, path: serde_json::Value| {
            let index = path.as_array().unwrap().len() - 1;
            parse(
                &serde_json::json!({ "version": 1, "segments": [{
                    "work_index": index, "attributes": ["partial"], "excerpt": excerpt,
                    "path": path,
                }]})
                .to_string(),
            )
            .unwrap()
        };
        let work =
            |id: &str, title: &str| serde_json::json!({ "id": id, "title": title, "name": title });
        let tags = |work, movement| WorkTags {
            work: Some(work),
            movement,
        };

        let sonata = hierarchy(SECTION, serde_json::json!([work("s178", SONATA)]));
        let labels = sonata.labels(tags(SONATA, Some(SECTION))).unwrap();
        assert_eq!(labels.id, mbid("s178"));
        assert_eq!(labels.work, SONATA);
        assert_eq!(
            labels.movement,
            Some(MovementName {
                levels: None,
                movement: SECTION.to_string()
            })
        );
        assert_eq!(labels.order, Some(Vec::new()));
        // Older versions of the plugin wrote no movement for it
        assert_eq!(sonata.labels(tags(SONATA, None)), None);

        // A movement that MusicBrainz links to a work of its own, not to
        // the suite, which the plugin reads the work and movement of from
        // the titles, is left to the tags
        let prelude = hierarchy(
            "Coda",
            serde_json::json!([work(
                "prelude",
                "Suite no. 1 in G major, BWV 1007: I. Prélude"
            )]),
        );
        assert_eq!(
            prelude.labels(tags(
                "Suite no. 1 in G major, BWV 1007",
                Some("Prélude: Coda")
            )),
            None
        );

        // A part with a catalogue number of its own, which is the work
        let first = "Piano Sonata no. 1 in F minor, op. 2 no. 1";
        let set = hierarchy(
            "1. Allegro",
            serde_json::json!([work("op2", "3 Piano Sonatas, op. 2"), work("op2no1", first)]),
        );
        let movement = |movement| {
            set.labels(tags(first, movement))
                .and_then(|labels| labels.movement)
                .map(|movement| movement.into_names().0)
        };
        assert_eq!(movement(Some("1. Allegro")).as_deref(), Some("1. Allegro"));
        assert_eq!(movement(None), None);
    }

    // A part of an act of an opera, as the plugin writes it: the act and
    // the part both have the place MusicBrainz gives them
    fn opera_part(name: &str, number: u32) -> serde_json::Value {
        serde_json::json!({ "version": 1, "segments": [{
            "path": [
                { "id": "carmen", "title": "Carmen, WD 31", "name": "Carmen, WD 31",
                  "number": null, "part_attributes": [] },
                { "id": "act1", "title": "Carmen, WD 31: Acte I", "name": "Acte I",
                  "number": 2, "part_attributes": ["act"] },
                { "id": "part", "title": name, "name": name, "number": number,
                  "part_attributes": ["number"] },
            ],
            "work_index": 0,
            "attributes": [],
        }]})
    }

    #[test]
    fn the_parts_of_an_act_have_no_place_number() {
        // Numbered in the score, and in their names
        assert_eq!(
            movement_of(&opera_part("No. 2 « Sur la place »", 1)).as_deref(),
            Some("Acte I: No. 2 « Sur la place »")
        );
        // Not numbered in the score: their place in the act would look
        // like a number of the score, e.g. "25. Entr’acte" after No. 11
        assert_eq!(
            movement_of(&opera_part("Entr’acte", 25)).as_deref(),
            Some("Acte I: Entr’acte")
        );
        assert_eq!(
            movement_of(&opera_part("Dialogue « Regardez donc cette petite »", 2)).as_deref(),
            Some("Acte I: Dialogue « Regardez donc cette petite »")
        );

        // A track linked to the whole act is named after it, without its
        // place in the opera
        let mut whole_act = opera_part("", 0);
        whole_act["segments"][0]["path"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert_eq!(movement_of(&whole_act).as_deref(), Some("Acte I"));
    }

    #[test]
    fn work_hierarchy_numbers_the_lowest_level() {
        let wtc = ("wtc", "The Well-Tempered Clavier", None);
        let book = ("book1", "Book I", Some(1));
        let pf = ("pf12", "Prelude and Fugue no. 12 in F minor", Some(12));
        assert_eq!(
            movement(&[&[wtc, book, pf, ("p", "Prelude", Some(1))]]).as_deref(),
            Some("Book I: Prelude and Fugue no. 12 in F minor: 1. Prelude")
        );

        // The levels in common are only named once
        let otello = ("otello", "Otello", None);
        let act = ("act4", "Atto IV", Some(5));
        assert_eq!(
            movement(&[
                &[otello, act, ("a", "“Era più calmo?”", Some(1))],
                &[otello, act, ("b", "“Ave Maria”", Some(4))],
            ])
            .as_deref(),
            Some("Atto IV: 1, 4. “Era più calmo?” / “Ave Maria”")
        );
        let opera = ("opera", "Opera", None);
        assert_eq!(
            movement(&[
                &[opera, ("act1", "Act I", Some(1)), ("f", "Finale", Some(9))],
                &[
                    opera,
                    ("act2", "Act II", Some(2)),
                    ("i", "Introduction", Some(1))
                ],
            ])
            .as_deref(),
            Some("Act I: 9. Finale / Act II: 1. Introduction")
        );
    }

    #[test]
    fn work_hierarchy_separates_the_levels_above_the_movement() {
        let name = |paths: &[&[Work]]| {
            work_hierarchy_labels(&hierarchy(paths))
                .unwrap()
                .movement
                .unwrap()
        };
        let wtc = ("wtc", "The Well-Tempered Clavier", None);
        let book = ("book1", "Book I", Some(1));
        let pf = ("pf1", "Prelude and Fugue no. 1", Some(1));
        assert_eq!(
            name(&[&[wtc, book, pf, ("p", "Prelude", Some(1))]]),
            MovementName {
                levels: Some("Book I: Prelude and Fugue no. 1".to_string()),
                movement: "1. Prelude".to_string(),
            }
        );
        assert_eq!(
            name(&[&[SUITE, ("v", "Passepied I", Some(5))]]),
            MovementName {
                levels: None,
                movement: "5. Passepied I".to_string(),
            }
        );
        // Only the levels in common are above the movements
        let opera = ("opera", "Opera", None);
        assert_eq!(
            name(&[
                &[opera, ("act1", "Act I", Some(1)), ("f", "Finale", Some(9))],
                &[
                    opera,
                    ("act2", "Act II", Some(2)),
                    ("i", "Introduction", Some(1))
                ],
            ]),
            MovementName {
                levels: None,
                movement: "Act I: 9. Finale / Act II: 1. Introduction".to_string(),
            }
        );
    }

    #[test]
    fn work_hierarchy_keeps_the_numbers_in_names() {
        let part = ("part2", "Part II", Some(2));
        let chorus = ("22", "no. 22. Chorus “Behold the Lamb of God”", Some(1));
        assert_eq!(
            movement(&[&[MESSIAH, part, chorus]]).as_deref(),
            Some("Part II: no. 22. Chorus “Behold the Lamb of God”")
        );
        // Without a number, there is none
        assert_eq!(
            movement(&[&[MESSIAH, part, ("x", "Chorus", None)]]).as_deref(),
            Some("Part II: Chorus")
        );
    }

    #[test]
    fn work_hierarchy_is_ignored_when_it_does_not_fit() {
        // Parts of different works, e.g. the same movement in two
        // catalogues
        assert_eq!(
            labels(&[
                &[("t1", "Mass, T 1", None), ("a", "Benedictus", Some(5))],
                &[("p31", "Mass, P. 31", None), ("b", "Benedictus", Some(4))],
            ]),
            None
        );
        // A work without parts, as the tags may know its parent work
        assert_eq!(labels(&[&[("song", "Song", None)]]), None);
        // A tag from a version of the plugin that didn't pick the work
        let json = r#"{"version":1,"segments":[{"path":[
            {"id":"s","title":"Suite","name":"Suite","position":null},
            {"id":"p","title":"Suite: I. Prélude","name":"Prélude","position":1}
        ]}]}"#;
        assert_eq!(work_hierarchy_labels(json), None);
        assert_eq!(work_hierarchy_labels("not json"), None);
        assert_eq!(
            work_hierarchy_labels(r#"{"version":2,"segments":[]}"#),
            None
        );
        assert_eq!(
            work_hierarchy_labels(r#"{"version":1,"segments":[]}"#),
            None
        );
    }

    #[test]
    fn an_arrangement_says_what_it_arranges() {
        let partita = "Violin Partita no. 2 in D minor, BWV 1004";
        let tag = |disambiguation: &str| {
            serde_json::json!({ "version": 1, "segments": [{ "work_index": 0, "path": [
                { "id": "catch-all", "title": partita, "name": partita,
                  "disambiguation": disambiguation,
                  "arrangement_of": { "id": "partita", "title": partita } },
                { "id": "chaconne", "title": format!("{partita}: V. Chaconne"),
                  "name": "Chaconne", "number": 5, "position": 5,
                  "disambiguation": "", "arrangement_of": null },
            ]}]})
            .to_string()
        };
        let arrangement = |disambiguation| {
            parse(&tag(disambiguation))
                .and_then(|hierarchy| hierarchy.labels(WorkTags::default()))
                .and_then(|labels| labels.arrangement)
        };

        // MusicBrainz's catch-all for the arrangements of the partita, which
        // a recording of the Chaconne on the lute is linked to, is only an
        // arrangement, however it's spelled
        for catch_all in [
            "catch-all for arrangements",
            "Catch all for arrangements",
            "catch\u{2010}all for arrangements",
            "",
        ] {
            assert_eq!(
                arrangement(catch_all),
                Some(Arrangement {
                    of: partita.to_string(),
                    of_id: Some(mbid("partita")),
                    label: None
                }),
                "{catch_all}"
            );
        }
        // An arrangement of its own says what it is, which is searched
        let busoni = arrangement("for piano, Busoni").unwrap();
        assert_eq!(busoni.label.as_deref(), Some("for piano, Busoni"));
        let hierarchy = parse(&tag("for piano, Busoni")).unwrap();
        assert!(hierarchy.search_names().join(" ").contains("Busoni"));

        // Not from older versions of the plugin, nor for an original
        let older = serde_json::json!({ "version": 1, "segments": [{ "work_index": 0, "path": [
            { "id": "partita", "title": partita, "name": partita },
            { "id": "chaconne", "title": format!("{partita}: V. Chaconne"),
              "name": "Chaconne", "number": 5, "position": 5 },
        ]}]});
        let labels = parse(&older.to_string())
            .and_then(|hierarchy| hierarchy.labels(WorkTags::default()))
            .unwrap();
        assert_eq!(labels.arrangement, None);
    }

    // The plugin writes MBIDs: a crafted tag's id that isn't one could be
    // another work's key, see `named_work_key()`, or several of the ids of
    // its parts, so the work is left to the tags, and what it arranges
    // has no id
    #[test]
    fn ids_that_are_not_mbids_are_not_taken() {
        let tag = |work: &str, part: &str, of: &str| {
            serde_json::json!({ "version": 1, "segments": [{ "work_index": 0, "path": [
                { "id": work, "title": "Mass", "name": "Mass",
                  "arrangement_of": { "id": of, "title": "Messe" } },
                { "id": part, "title": "Mass: Kyrie", "name": "Kyrie", "number": 1 },
            ]}]})
            .to_string()
        };
        let labels =
            |json: String| WorkHierarchy::parse(&json).and_then(|h| h.labels(WorkTags::default()));
        let (work, part, of) = (mbid("mass"), mbid("kyrie"), mbid("messe"));
        let sound = labels(tag(&work, &part, &of)).unwrap();
        assert_eq!(sound.id, work);
        assert_eq!(sound.arrangement.unwrap().of_id, Some(of.clone()));
        assert_eq!(
            labels(tag("t:mass\u{1f}johann sebastian bach", &part, &of)),
            None
        );
        assert_eq!(labels(tag(&work, &format!("{part}\n{work}"), &of)), None);
        let forged = labels(tag(&work, &part, "t:messe\u{1f}")).unwrap();
        assert_eq!(forged.arrangement.unwrap().of_id, None);
    }

    #[test]
    fn a_whole_part_that_arranges_a_work_says_what_it_arranges() {
        // A part of Busoni's set of chorale preludes, which the plugin picks
        // as the work, as it arranges a whole chorale
        let set = "10 Choral Preludes, BV B 27";
        let chorale = "Nun komm' der Heiden Heiland, BWV 659, BV B 27/3";
        let original = "Nun komm, der Heiden Heiland, BWV 659.2";
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 1, "path": [
            { "id": "set", "title": set, "name": set, "disambiguation": "",
              "arrangement_of": null },
            { "id": "chorale", "title": chorale, "name": chorale, "number": 3, "position": 3,
              "disambiguation": "for piano, Busoni",
              "arrangement_of": { "id": "bwv659", "title": original } },
        ]}]});
        let labels = work_hierarchy_labels(&json.to_string()).unwrap();
        assert_eq!(
            (labels.id, labels.work.as_str()),
            (mbid("chorale"), chorale)
        );
        assert!(labels.movement.is_none());
        assert_eq!(labels.order, None);
        assert_eq!(labels.collection.as_deref(), Some(set));
        assert_eq!(
            labels.arrangement,
            Some(Arrangement {
                of: original.to_string(),
                of_id: Some(mbid("bwv659")),
                label: Some("for piano, Busoni".to_string()),
            })
        );
    }

    #[test]
    fn the_work_is_the_one_the_plugin_picks() {
        // A Prelude and Fugue of The Well-Tempered Clavier, which has a
        // catalogue number of its own
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 2, "path": [
            { "id": "wtc", "title": "The Well-Tempered Clavier",
              "name": "The Well-Tempered Clavier", "number": null },
            { "id": "book1", "title": "The Well-Tempered Clavier, Book I",
              "name": "Book I", "number": 1 },
            { "id": "bwv846",
              "title": "The Well-Tempered Clavier, Book I: Prelude and Fugue no. 1 in C major, BWV 846",
              "name": "Prelude and Fugue no. 1 in C major, BWV 846", "number": 1 },
            { "id": "f", "title": "…: Fugue", "name": "Fugue", "number": 2 },
        ]}]});
        assert_eq!(
            work_hierarchy_labels(&json.to_string()),
            Some(WorkLabels {
                work: "Prelude and Fugue no. 1 in C major, BWV 846".to_string(),
                title:
                    "The Well-Tempered Clavier, Book I: Prelude and Fugue no. 1 in C major, BWV 846"
                        .to_string(),
                movement: Some(MovementName {
                    levels: None,
                    movement: "2. Fugue".to_string(),
                }),
                composers: Vec::new(),
                id: mbid("bwv846"),
                collection: Some("The Well-Tempered Clavier, Book I".to_string()),
                order: Some(vec![2]),
                arrangement: None,
                part_ids: vec![mbid("f")],
            })
        );

        let wtc = ("wtc", "The Well-Tempered Clavier", None);
        let book = ("book1", "Book I", Some(1));
        let pf = (
            "bwv846",
            "Prelude and Fugue no. 1 in C major, BWV 846",
            Some(1),
        );
        let prelude = ("p", "Prelude", Some(1));
        let fugue = ("f", "Fugue", Some(2));
        // Both movements of it
        assert_eq!(
            labels_at(&[&[wtc, book, pf, prelude], &[wtc, book, pf, fugue]], 2),
            Some((
                "Prelude and Fugue no. 1 in C major, BWV 846".to_string(),
                "1–2. Prelude / Fugue".to_string()
            ))
        );
        // The ids of the parts of the work, at every level below it, each
        // once, which an arrangement of one of them finds the work by
        let part_ids = |paths: &[&[Work]], work_index| {
            work_hierarchy_labels(&hierarchy_at(paths, work_index)).map(|labels| labels.part_ids)
        };
        assert_eq!(
            part_ids(&[&[wtc, book, pf, prelude], &[wtc, book, pf, fugue]], 2),
            Some(vec![mbid("p"), mbid("f")])
        );
        assert_eq!(
            part_ids(&[&[wtc, book, pf, prelude], &[wtc, book, pf, fugue]], 1),
            Some(vec![mbid("bwv846"), mbid("p"), mbid("f")])
        );
        // A whole Prelude and Fugue in one track is a work, not a movement
        assert_eq!(part_ids(&[&[wtc, book, pf]], 2), Some(Vec::new()));
        assert_eq!(
            labels_at(&[&[wtc, book, pf]], 2),
            Some((
                "Prelude and Fugue no. 1 in C major, BWV 846".to_string(),
                String::new()
            ))
        );
        // Movements of two of them, which are only parts of the same
        // collection
        let pf2 = (
            "bwv847",
            "Prelude and Fugue no. 2 in C minor, BWV 847",
            Some(2),
        );
        assert_eq!(
            labels(&[&[wtc, book, pf, fugue], &[wtc, book, pf2, prelude]]),
            Some((
                "The Well-Tempered Clavier".to_string(),
                "Book I: Prelude and Fugue no. 1 in C major, BWV 846: 2. Fugue / Prelude and Fugue no. 2 in C minor, BWV 847: 1. Prelude"
                    .to_string()
            ))
        );
    }

    #[test]
    fn names_with_their_own_numbers() {
        for name in [
            "no. 22. Chorus",
            "No. 9 Interlude",
            "Nr. 3. Der arme Peter",
            "28. Recitativo",
            "1a. Introduction",
            "16: (Minuet)",
            "LXVII. Diffusa est gratia",
            "b. Benedictus",
            "IV) Finale",
            // Parts of a number
            "IIIa. [Allegro]",
            "XXVIIa. Arie (Sopran, Alt) und Chor",
            // No. 50a of the St Matthew Passion
            "La. Recitativo (Evangelista)",
            "12a Recitativo \"Und Hannas sandte ihn gebunden\"",
            "IIa-b. Andante quasi Allegretto [Bars 1-50]",
        ] {
            assert!(is_numbered(name), "{name}");
        }
        for name in [
            "Prelude",
            "Nocturne",
            "No vale la pena",
            "1812 Overture",
            "Credo",
            "Vivace",
            "I lacci tende più forti",
            "Scena I. (no. 1) Duetto",
            "D. 960",
            "2 Waltzes, op. 54",
            "Il Contento",
            "La Balançoire",
            "In der Ferne",
        ] {
            assert!(!is_numbered(name), "{name}");
        }
    }

    #[test]
    fn number_ranges_join_consecutive_numbers() {
        assert_eq!(number_ranges(&[5]), "5");
        assert_eq!(number_ranges(&[5, 6]), "5–6");
        assert_eq!(number_ranges(&[1, 2, 3, 5]), "1–3, 5");
        assert_eq!(number_ranges(&[6, 5]), "6, 5");
        // The largest number a tag can give, followed by another
        assert_eq!(number_ranges(&[u32::MAX, 1]), format!("{}, 1", u32::MAX));
    }

    // MusicBrainz ids of composers, see `is_mbid()`
    const A: &str = "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa";
    const B: &str = "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb";
    const C: &str = "cccccccc-cccc-cccc-cccc-cccccccccccc";

    #[test]
    fn composer_ids_are_read_from_the_performed_works() {
        let json = serde_json::json!({
            "version": 1,
            "segments": [
                { "path": [
                    { "id": "w1", "composers": [{ "id": A, "name": "A" }] },
                    { "id": "w2", "composers": [{ "id": B, "name": "B" }] },
                ] },
                { "path": [
                    { "id": "w3", "composers": [
                        { "id": B, "name": "B" }, { "id": C, "name": "C" },
                    ] },
                ] },
            ],
        });
        assert_eq!(
            work_hierarchy_composer_ids(&json.to_string()),
            Some(vec![B.to_string(), C.to_string()])
        );

        // Tags written before the plugin recorded composers
        let json = r#"{"version":1,"segments":[{"path":[{"id":"w1"}]}]}"#;
        assert_eq!(work_hierarchy_composer_ids(json), None);
        // Or by a lookup that failed
        let json = r#"{"version":1,"segments":[{"path":[{"id":"w1","composers":null}]}]}"#;
        assert_eq!(work_hierarchy_composer_ids(json), None);
    }

    // A crafted tag takes the room of a few works, whatever its length:
    // the lists keep their first items, and a tag that's too large isn't
    // read
    #[test]
    fn a_hierarchy_of_any_length_keeps_a_few_works() {
        let list = |item: &str, n: usize| vec![item; n].join(",");
        let json = format!(
            r#"{{"version":1,"segments":[{{"path":[{}]}}]}}"#,
            list("{}", 10_000)
        );
        let hierarchy = parse(&json).unwrap();
        assert_eq!(hierarchy.segments[0].path.len(), MAX_PATH_LEN);

        let json = format!(
            r#"{{"version":1,"segments":[{}]}}"#,
            list(r#"{"path":[]}"#, 1000)
        );
        assert_eq!(parse(&json).unwrap().segments.len(), MAX_SEGMENTS);

        // A work's lists, which can be null
        let json = format!(
            r#"{{"version":1,"segments":[{{"attributes":[{names}],"path":[{{"id":"w1",
                "aliases":[{names}],"composers":[{composers}],"writers":[{composers}],
                "arrangers":[{composers}],
                "part_attributes":[{names}],"collections":null}}]}}]}}"#,
            names = list(r#""a""#, 10_000),
            composers = list(r#"{"id":"c1"}"#, 10_000),
        );
        let hierarchy = parse(&json).unwrap();
        let segment = &hierarchy.segments[0];
        assert_eq!(segment.attributes.len(), MAX_LIST_LEN);
        let work = &segment.path[0];
        assert_eq!(work.id.as_deref(), Some(mbid("w1").as_str()));
        assert_eq!(work.aliases.as_ref().map(Vec::len), Some(MAX_LIST_LEN));
        assert_eq!(work.composers.as_ref().map(Vec::len), Some(MAX_LIST_LEN));
        assert_eq!(work.writers.as_ref().map(Vec::len), Some(MAX_LIST_LEN));
        assert_eq!(work.arrangers.as_ref().map(Vec::len), Some(MAX_LIST_LEN));
        // No more of them together than a credit has
        assert_eq!(
            work.music_credits().map(|credited| credited.len()),
            Some((2 * MAX_LIST_LEN).min(credits::MAX_CREDITS))
        );
        assert_eq!(work.part_attributes.len(), MAX_LIST_LEN);
        assert!(work.collections.is_none());

        // What's read past is still JSON, or the tag isn't read
        let json = format!(
            r#"{{"version":1,"segments":[{{"path":[{},{{"id":}}]}}]}}"#,
            list("{}", 100)
        );
        assert!(parse(&json).is_none());

        let json = format!(
            r#"{{"version":1,"segments":[],"x":"{}"}}"#,
            "a".repeat(MAX_HIERARCHY_SIZE)
        );
        assert!(parse(&json).is_none());
    }

    #[test]
    fn composer_ids_are_inherited_from_the_nearest_parent() {
        let json = serde_json::json!({
            "version": 1,
            "segments": [
                { "path": [
                    { "id": "opera", "composers": [{ "id": A }] },
                    { "id": "act", "composers": [{ "id": B }] },
                    { "id": "scene", "composers": null },
                    { "id": "number", "composers": [] },
                ] },
                // A work with its own composers keeps them
                { "path": [
                    { "id": "suite", "composers": [{ "id": A }] },
                    { "id": "dance", "composers": [{ "id": C }] },
                ] },
                // And one with none anywhere adds nothing
                { "path": [{ "id": "song", "composers": [] }] },
            ],
        });
        assert_eq!(
            work_hierarchy_composer_ids(&json.to_string()),
            Some(vec![B.to_string(), C.to_string()])
        );
    }

    // Many songs credit their writers, for the words and the music, rather
    // than a composer, which a verse that credits no one takes from the
    // song, and not from the musical the song is in
    #[test]
    fn writers_credit_the_music_as_composers_do() {
        let json = serde_json::json!({
            "version": 1,
            "segments": [
                { "path": [
                    { "id": "musical", "composers": [{ "id": A }], "writers": [] },
                    { "id": "song", "composers": [], "writers": [{ "id": B }] },
                    { "id": "verse", "composers": [], "writers": [] },
                ] },
                // A work credits both, once each
                { "path": [
                    { "id": "show", "composers": [{ "id": A }],
                      "writers": [{ "id": C }, { "id": B }] },
                ] },
            ],
        });
        assert_eq!(
            work_hierarchy_composer_ids(&json.to_string()),
            Some(vec![B.to_string(), A.to_string(), C.to_string()])
        );
        // Tags written before the plugin recorded the writers give only
        // the composers, as the plugin gave them
        let json = serde_json::json!({ "version": 1, "segments": [{ "path": [
            { "id": "musical", "composers": [{ "id": A }] },
            { "id": "song", "composers": [] },
        ] }] });
        assert_eq!(
            work_hierarchy_composer_ids(&json.to_string()),
            Some(vec![A.to_string()])
        );

        // The work's names them too, for a song with a catalogue number of
        // its own that is the work
        let artist = |name: &str| serde_json::json!([{ "id": name, "name": name }]);
        let work = |id: &str, composers, writers| {
            serde_json::json!({ "id": id, "title": id, "name": id,
                                "composers": composers, "writers": writers })
        };
        let json = serde_json::json!({ "version": 1, "segments": [{
            "work_index": 1, "path": [
                work("musical", artist("Composer"), serde_json::json!([])),
                work("song", serde_json::json!([]), artist("Writer")),
            ],
        }] });
        assert_eq!(
            work_hierarchy_labels(&json.to_string()).map(|labels| labels.composers),
            Some(vec!["Writer".to_string()])
        );

        // One who wrote the music and the words is named once, as a blank
        // name isn't at all
        let both = serde_json::json!([{ "id": B, "name": "Writer " }, { "id": C, "name": " " }]);
        let json = serde_json::json!({ "version": 1, "segments": [{
            "work_index": 1, "path": [
                work("musical", artist("Composer"), serde_json::json!([])),
                work("song", artist("Writer"), both),
            ],
        }] });
        assert_eq!(
            work_hierarchy_labels(&json.to_string()).map(|labels| labels.composers),
            Some(vec!["Writer".to_string()])
        );
    }

    #[test]
    fn work_hierarchy_replaces_the_work_tags() {
        // Whatever the work and movement tags say
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::Work, "Messiah, HWV 56: Part II".to_string());
        tag.insert_text(ItemKey::Movement, "Chorus".to_string());
        tag.insert_text(ItemKey::MovementNumber, "1".to_string());
        let part = ("part2", "Part II", Some(2));
        let chorus = ("22", "no. 22. Chorus", Some(1));
        let extra = ExtraComments {
            work_hierarchy: Some(with_mbids(&hierarchy(&[&[MESSIAH, part, chorus]]))),
            ..Default::default()
        };
        let credits = TrackCredits::from_tag(&tag, &extra);
        assert_eq!(credits.work.as_deref(), Some("Messiah, HWV 56"));
        assert_eq!(
            credits.movement_label().as_deref(),
            Some("Part II: no. 22. Chorus")
        );
    }

    // An arrangement whose movements a track performs credits its arranger
    // on the arrangement, which Picard's arranger tag leaves out, and the
    // tag's arrangers come first, each once
    #[test]
    fn the_arrangers_of_every_level_join_the_tags() {
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::Arranger, "Ferruccio Busoni".to_string());
        let arranger = |name: &str| serde_json::json!({ "id": name, "name": name });
        let json = serde_json::json!({ "version": 1, "segments": [{
            "work_index": 0, "path": [
                { "id": "suite", "title": "Suite", "name": "Suite",
                  "arrangers": [arranger("Maurice Ravel"), arranger(" ")] },
                { "id": "i", "title": "Suite: I. Prelude", "name": "Prelude", "number": 1,
                  "arrangers": [arranger("Ferruccio Busoni"), arranger("Maurice Ravel")] },
            ],
        }]});
        let extra = ExtraComments {
            work_hierarchy: Some(with_mbids(&json.to_string())),
            ..Default::default()
        };
        assert_eq!(
            parse(&json.to_string()).unwrap().arrangers(),
            ["Maurice Ravel", "Ferruccio Busoni"]
        );
        let credits = TrackCredits::from_tag(&tag, &extra);
        assert_eq!(credits.arrangers, ["Ferruccio Busoni", "Maurice Ravel"]);
    }

    // A section of a work in a track is a movement of the work its id
    // names, as the library keeps the work's recordings in one track by it
    #[test]
    fn a_section_keeps_the_id_of_its_work() {
        let sonata = "Piano Sonata in B minor, S. 178";
        let section = "IV. Allegro energico (Fugato)";
        let mut tag = Tag::new(TagType::VorbisComments);
        tag.insert_text(ItemKey::Work, sonata.to_string());
        tag.insert_text(ItemKey::Movement, section.to_string());
        let json = serde_json::json!({ "version": 1, "segments": [{
            "work_index": 0, "attributes": ["partial"], "excerpt": section, "path": [
                { "id": "s178", "title": sonata, "name": sonata },
            ],
        }]});
        let extra = ExtraComments {
            work_hierarchy: Some(with_mbids(&json.to_string())),
            ..Default::default()
        };
        let credits = TrackCredits::from_tag(&tag, &extra);
        assert!(credits.is_movement());
        assert_eq!(credits.work_id, Some(mbid("s178")));
        assert_eq!(credits.movement_label().as_deref(), Some(section));
    }

    #[test]
    fn work_hierarchy_is_read_from_ape_mp3_and_mp4_tags() {
        use lofty::{
            ape::{ApeItem, ApeTag},
            id3::v2::Id3v2Tag,
            mp4::{Atom, AtomData, AtomIdent, Ilst},
            tag::ItemValue,
        };

        let json = r#"{"version":1,"segments":[]}"#;
        // As MusicBrainz Picard writes the tags it has no field for
        let mut ape = ApeTag::new();
        for (key, value) in [("Work_Hierarchy", json), ("Cuesheet", "FILE")] {
            ape.insert(ApeItem::new(key.to_string(), ItemValue::Text(value.to_string())).unwrap());
        }
        let extra = ExtraComments::from_ape(Some(&ape));
        assert_eq!(extra.work_hierarchy.as_deref(), Some(json));
        assert_eq!(extra.cue_sheet.as_deref(), Some("FILE"));
        let mut id3v2 = Id3v2Tag::new();
        let _ = id3v2.insert_user_text("work_hierarchy".to_string(), json.to_string());
        assert_eq!(
            ExtraComments::from_id3v2(Some(&id3v2), false)
                .work_hierarchy
                .as_deref(),
            Some(json)
        );
        let mut ilst = Ilst::new();
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "work_hierarchy".into(),
            },
            AtomData::UTF8(json.to_string()),
        ));
        assert_eq!(
            ExtraComments::from_mp4(Some(&ilst))
                .work_hierarchy
                .as_deref(),
            Some(json)
        );

        assert_eq!(
            ExtraComments::from_id3v2(Some(&Id3v2Tag::new()), false).work_hierarchy,
            None
        );
        assert_eq!(ExtraComments::from_mp4(None).work_hierarchy, None);
        assert_eq!(ExtraComments::from_ape(None).work_hierarchy, None);

        // The recording date the plugin writes, the same way
        let date = "1937-11-08/1938-03-08";
        let mut comments = lofty::ogg::tag::VorbisComments::default();
        comments.push("RECORDINGDATE".to_string(), date.to_string());
        assert_eq!(
            ExtraComments::from_vorbis(Some(&comments))
                .recording_date
                .as_deref(),
            Some(date)
        );
        let mut ape = ApeTag::new();
        ape.insert(
            ApeItem::new(
                "Recordingdate".to_string(),
                ItemValue::Text(date.to_string()),
            )
            .unwrap(),
        );
        assert_eq!(
            ExtraComments::from_ape(Some(&ape))
                .recording_date
                .as_deref(),
            Some(date)
        );
        // In other capitals, as other taggers write it
        let mut id3v2 = Id3v2Tag::new();
        let _ = id3v2.insert_user_text("RecordingDate".to_string(), date.to_string());
        assert_eq!(
            ExtraComments::from_id3v2(Some(&id3v2), false)
                .recording_date
                .as_deref(),
            Some(date)
        );
        let mut ilst = Ilst::new();
        ilst.insert(Atom::new(
            AtomIdent::Freeform {
                mean: "com.apple.iTunes".into(),
                name: "RECORDINGDATE".into(),
            },
            AtomData::UTF8(date.to_string()),
        ));
        assert_eq!(
            ExtraComments::from_mp4(Some(&ilst))
                .recording_date
                .as_deref(),
            Some(date)
        );
    }

    #[test]
    fn work_composers_are_those_of_the_work_not_the_movement() {
        let work = |id: &str, name: &str, composers: serde_json::Value| serde_json::json!({ "id": id, "title": name, "name": name, "composers": composers });
        // The composers of the work at `work_index`
        let composers = |work_index: usize, path: Vec<serde_json::Value>| {
            let json = serde_json::json!({ "version": 1, "segments": [
                { "path": path, "work_index": work_index },
            ] });
            work_hierarchy_labels(&json.to_string()).map(|labels| labels.composers)
        };
        let vivaldi = serde_json::json!([{ "id": "aaaa", "name": "Antonio Vivaldi" }]);

        // MusicBrainz credits Bottesini on two movements of RV 531, which
        // would split the work in the queue
        assert_eq!(
            composers(
                0,
                vec![
                    work(
                        "rv531",
                        "Concerto for Two Cellos in G minor, RV 531",
                        vivaldi
                    ),
                    work(
                        "largo",
                        "Largo",
                        serde_json::json!([
                            { "id": "bbbb", "name": "Giovanni Bottesini" },
                            { "id": "aaaa", "name": "Antonio Vivaldi" },
                        ]),
                    ),
                ]
            ),
            Some(vec!["Antonio Vivaldi".to_string()])
        );

        // A part of a collection that is the work has its own, or else
        // those of the nearest work above it with some
        let bach = serde_json::json!([{ "id": "cccc", "name": "Johann Sebastian Bach" }]);
        let wtc = |pf_composers| {
            composers(
                2,
                vec![
                    work("wtc", "The Well-Tempered Clavier", bach.clone()),
                    work("book1", "Book I", serde_json::json!([])),
                    work(
                        "bwv846",
                        "Prelude and Fugue no. 1 in C major, BWV 846",
                        pf_composers,
                    ),
                    work("f", "Fugue", serde_json::Value::Null),
                ],
            )
        };
        let anon = serde_json::json!([{ "id": "dddd", "name": "Anonymous" }]);
        assert_eq!(wtc(anon), Some(vec!["Anonymous".to_string()]));
        assert_eq!(
            wtc(serde_json::Value::Null),
            Some(vec!["Johann Sebastian Bach".to_string()])
        );

        // And none if no work has any
        assert_eq!(
            composers(
                0,
                vec![
                    work("fvb", "Fitzwilliam Virginal Book", serde_json::json!([])),
                    work("walsingham", "Walsingham", serde_json::Value::Null),
                ]
            ),
            Some(Vec::new())
        );
    }

    #[test]
    fn the_order_of_a_movement_is_its_place_in_each_level() {
        let order = |path: serde_json::Value| {
            let json = serde_json::json!({ "version": 1, "segments": [
                { "path": path, "work_index": 0 },
            ] });
            work_hierarchy_labels(&json.to_string()).and_then(|labels| labels.order)
        };
        // An act has no number, but its position still orders it
        assert_eq!(
            order(serde_json::json!([
                { "id": "carmen", "title": "Carmen", "name": "Carmen" },
                { "id": "act2", "title": "Carmen: Acte II", "name": "Acte II",
                  "number": 2, "position": 2, "part_attributes": ["act"] },
                { "id": "no12", "title": "…", "name": "Chanson bohème", "number": 12,
                  "position": 1 },
            ])),
            Some(vec![2, 1])
        );
        // Without a position, the number
        assert_eq!(
            order(serde_json::json!([
                { "id": "s", "title": "Suite", "name": "Suite" },
                { "id": "p", "title": "Suite: III. Sarabande", "name": "Sarabande", "number": 3 },
            ])),
            Some(vec![3])
        );
        // A level with neither leaves the order unknown
        assert_eq!(
            order(serde_json::json!([
                { "id": "s", "title": "Suite", "name": "Suite" },
                { "id": "p", "title": "Suite: Sarabande", "name": "Sarabande" },
            ])),
            Some(Vec::new())
        );
    }

    #[test]
    fn a_work_is_in_the_collection_it_is_part_of() {
        let labels = |path: serde_json::Value, work_index: usize| {
            let json = serde_json::json!({ "version": 1, "segments": [
                { "path": path, "work_index": work_index },
            ] });
            work_hierarchy_labels(&json.to_string()).unwrap()
        };
        // The work above it
        let labels_of_fugue = labels(
            serde_json::json!([
                { "id": "book1", "title": "The Well-Tempered Clavier, Book I", "name": "Book I" },
                { "id": "bwv846", "title": "…: Prelude and Fugue no. 1 in C major, BWV 846",
                  "name": "Prelude and Fugue no. 1 in C major, BWV 846", "number": 1,
                  "collections": [{ "id": "c", "title": "Not this one" }] },
                { "id": "f", "title": "…: Fugue", "name": "Fugue", "number": 2 },
            ]),
            1,
        );
        assert_eq!(labels_of_fugue.id, mbid("bwv846"));
        assert_eq!(
            labels_of_fugue.collection.as_deref(),
            Some("The Well-Tempered Clavier, Book I")
        );
        // Or else the first collection it's in
        let labels_of_song = labels(
            serde_json::json!([
                { "id": "song", "title": "Ständchen", "name": "Ständchen",
                  "collections": [
                      { "id": "sg", "title": "Schwanengesang, D 957", "position": 4 },
                      { "id": "x", "title": "Another" },
                  ] },
                { "id": "v", "title": "Ständchen: Verse 1", "name": "Verse 1", "number": 1 },
            ]),
            0,
        );
        assert_eq!(
            labels_of_song.collection.as_deref(),
            Some("Schwanengesang, D 957")
        );
        assert_eq!(labels_of_song.order, Some(vec![1]));
    }

    #[test]
    fn the_names_of_all_the_works_are_searched() {
        let json = serde_json::json!({ "version": 1, "segments": [{ "work_index": 2,
            "excerpt": "Ia. Overture",
            "path": [
                { "id": "wtc", "title": "The Well-Tempered Clavier",
                  "name": "The Well-Tempered Clavier", "type": "Song",
                  "collections": [{ "id": "c", "title": "Keyboard Works" }],
                  "aliases": ["Das Wohltemperierte Klavier", "The Well-Tempered Clavier"] },
                { "id": "book1", "title": "The Well-Tempered Clavier, Book I", "name": "Book I",
                  "aliases": null },
                { "id": "f", "title": "Fugue", "name": "Fugue" },
            ] }] });
        let text = parse(&json.to_string()).unwrap().search_names().join(" ");
        assert_eq!(
            text,
            "The Well-Tempered Clavier Keyboard Works Das Wohltemperierte Klavier \
             The Well-Tempered Clavier, Book I Book I Fugue Ia. Overture"
        );
    }
}
