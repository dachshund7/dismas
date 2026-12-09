// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The search syntax of the queue's search and of the album search, which
//! smart playlists made by the user will be written in too: words, fields
//! (`composer:bach`, `year:<1970`), `OR`, `-` or `NOT`, parentheses, and
//! quotes. There's one grammar, read leniently for a search box
//! (`Mode::Search`) and strictly for a rule that's saved (`Mode::Rule`),
//! so that a typo can't be saved as a search for plain words. The meaning
//! of a saved rule must never change, so the syntax later features need is
//! refused now, see `Problem`.
//!
//! - The lexer works on the raw text, and only ASCII `-`, `"`, `(` and `)`
//!   are syntax; values are folded afterwards (`normalize_search_text()`),
//!   so a pasted minus sign never negates.
//! - A query matches a track through one evaluator, `Query::matches()`,
//!   in the queue and, through a function of SQLite, in the library.
//! - A term on a field the track has no value for is false, and `-` makes
//!   it true. `field:!=x` is `-field:=x`, and `has:field` tests whether
//!   there's a value.
//! - While the text has an error, such as `year:abc`, the query matches
//!   nothing, and the problem says why.

mod eval;
mod lexer;
mod parser;
mod print;
mod values;

use std::{borrow::Cow, ops::Range};

pub(crate) use eval::{Candidate, Context, plays_since};
// The times a date in the tags covers, which the library compares the
// recording dates of a work's tracks by
pub(crate) use values::Span;
pub(crate) use values::tagged_span;
use values::{CatalogTest, DateRange, NumberRange, PathTest};

use crate::{
    audio::{FieldCode, Flag},
    i18n::{i18n, i18n_k},
    tag_date::DateKind,
};

// The version of the syntax that saved rules are written in, so that a
// later one can read them as they were meant. `rule_files::from_file_text()`
// reads every version up to this one, and leaves a file in a later one
// alone, as made by a newer release; `rule_files::file_text()` writes the
// lowest version the rule's text needs (`syntax_of()`), so that a rule
// without the newer syntax stays readable by the older releases. Each name
// the syntax reads (fields, `is:` flags, directives, and the keys of
// `sort:`, `pick:`, `per:` and `by:`) has a `since()` with the syntax that
// brought it in, and a field's old names are in `Field::OLD_NAMES`; other
// syntax that a later version adds raises `Parser::syntax` where it's read.
// `SYNTAX_1_RULES` in the tests holds rules as syntax 1 wrote them, with
// what they print as now, so that no later syntax changes what they mean.
// The tests in `rule_files/tests.rs` that write `"syntax": 1` keep the 1:
// they stand for the files already saved.
//
// 2: `catalog:`, which syntax 1 calls `catalogue:`, a name still read (see
// `Field::OLD_NAMES`), so that rules saved before keep working
pub(crate) const SYNTAX_VERSION: u32 = 2;

// The version of the syntax that a rule's text needs, from the names it
// spells out. It's not kept in `Query`, whose equality tells a following
// whether its rule changed (`Following::holds()`), which a rule written
// with a field's old name and then with its new one hasn't
pub(crate) fn syntax_of(text: &str) -> u32 {
    parser::parse(text, Mode::Rule).1
}

// How deep parentheses can go
const MAX_DEPTH: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    // A search box: whatever doesn't parse is searched as text
    Search,
    // A rule to save: every problem is reported, see `Problem::is_error()`
    Rule,
}

// A parsed search
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Query {
    root: Node,
    // What the root looks at, worked out once, as each track matched asks
    needs: Needs,
    directives: Directives,
    problems: Vec<Problem>,
    mode: Mode,
}

impl Query {
    pub(crate) fn parse(text: &str, mode: Mode) -> Self {
        parser::parse(text, mode).0
    }

    // Whether it matches every track, as an empty search does, so that it
    // doesn't filter anything
    pub(crate) fn matches_all(&self) -> bool {
        self.root == Node::All && !self.has_errors()
    }

    // Whether it can't match a track, as while it has an error
    pub(crate) fn has_errors(&self) -> bool {
        self.problems
            .iter()
            .any(|problem| problem.is_error(self.mode))
    }

    pub(crate) fn problems(&self) -> &[Problem] {
        &self.problems
    }

    pub(crate) fn directives(&self) -> &Directives {
        &self.directives
    }

    // What the query looks at, so that only that is read for each track
    pub(crate) fn needs(&self) -> Needs {
        self.needs
    }

    // What carrying out the query as a smart playlist's rule reads: what
    // its terms look at, and what its directives pick and sort by, so that
    // the play stats are read once for both
    pub(crate) fn rule_needs(&self) -> Needs {
        let mut needs = self.needs;
        let directives = &self.directives;
        for key in directives.keys() {
            match key.by {
                // The shuffle goes by what was heard
                SortBy::Shuffle => needs.stats = true,
                SortBy::Field(field) => field.add_needs(&mut needs),
                SortBy::PlaysSince(_) => needs.listens = true,
                SortBy::Album
                | SortBy::Artist
                | SortBy::Composer
                | SortBy::Title
                | SortBy::Date(_)
                | SortBy::FileName
                | SortBy::Random => (),
            }
        }
        needs
    }

    // The query with its relative dates worked out at the time of
    // `context`, so that matching many tracks doesn't work them out for
    // each; `matches()` gives the same answers with it at that time
    pub(crate) fn at(&self, context: &Context) -> Self {
        let mut query = self.clone();
        query.root.resolve_dates(context.now);
        query
    }

    // Whether a track matches, at the time `context` gives for the relative
    // dates
    pub(crate) fn matches(&self, candidate: &Candidate, context: &Context) -> bool {
        !self.has_errors() && eval::matches(&self.root, candidate, context)
    }

    // The query written the way a saved rule keeps it, which reads back as
    // the same query, see `print`
    pub(crate) fn to_text(&self) -> String {
        print::query(&self.root, &self.directives)
    }

    // Its terms without its directives, as a search box takes them, which
    // read back as the same terms in a search
    pub(crate) fn terms_text(&self) -> String {
        print::terms(&self.root)
    }

    // The term of a rule that a field has a value, e.g.
    // `performer:="Musica Antiqua Köln"`, read from its text, so that it's
    // the term that the text of a rule printed with it reads back as
    pub(crate) fn equals(field: Field, value: &str) -> Self {
        Self::parse(
            &format!("{}:={}", field.name(), print::quoted(value)),
            Mode::Rule,
        )
    }

    // The term of a rule `is:` with a flag, or `has:` with a field
    pub(crate) fn flag(flag: IsFlag) -> Self {
        Self::of_root(Node::Is(flag))
    }

    pub(crate) fn has(field: Field) -> Self {
        Self::of_root(Node::Has(field))
    }

    fn of_root(root: Node) -> Self {
        Self {
            needs: root.needs(),
            root,
            directives: Directives::default(),
            problems: Vec::new(),
            mode: Mode::Rule,
        }
    }

    // The text of a rule that takes, by `by`, the tracks that every one of
    // the `queries` matches, without their directives. Save Search as Smart
    // Playlist… joins the search with what's picked beside it as queries,
    // not as texts, so that a search for `a OR b` stays whole:
    // `(a OR b) composer:=bach`, where the texts joined would find every
    // `a`. It's printed as `to_text()` prints a rule
    pub(crate) fn rule_of_all(queries: &[Self], by: Unit) -> String {
        let root = parser::and(queries.iter().map(|query| query.root.clone()).collect());
        let directives = Directives {
            by,
            ..Directives::default()
        };
        print::query(&root, &directives)
    }
}

// What a query looks at
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    // The text of the tags, for plain words
    pub(crate) search_key: bool,
    // The fields, see `FieldCode`
    pub(crate) fields: bool,
    pub(crate) path: bool,
    pub(crate) favorites: bool,
    // The play stats, for `plays:` and `played:`
    pub(crate) stats: bool,
    // When each listen that counted as a play ended, for `plays@-26w:`
    pub(crate) listens: bool,
    // When the track was added to the library
    pub(crate) added: bool,
    pub(crate) favorite_albums: bool,
    pub(crate) favorite_works: bool,
}

impl Needs {
    // Whether it needs what the library keeps of a track, see `TrackEntry`
    pub(crate) fn library_entry(&self) -> bool {
        self.added || self.favorite_albums || self.favorite_works
    }

    // Whether a play can change what it matches, by the play stats or by
    // when the listens ended
    pub(crate) fn any_plays(&self) -> bool {
        self.stats || self.listens
    }

    // Whether marking a favorite can change what it matches
    pub(crate) fn any_favorites(&self) -> bool {
        self.favorites || self.favorite_albums || self.favorite_works
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Node {
    // Every track, as for an empty search, or a term that isn't finished
    All,
    // A word or a quoted phrase, found anywhere in the text of the tags
    Word(String),
    Term(Term),
    // Whether a track has a value for a field
    Has(Field),
    Is(IsFlag),
    Not(Box<Node>),
    And(Vec<Node>),
    Or(Vec<Node>),
}

impl Node {
    // What the node looks at
    fn needs(&self) -> Needs {
        let mut needs = Needs::default();
        self.add_needs(&mut needs);
        needs
    }

    fn add_needs(&self, needs: &mut Needs) {
        match self {
            Self::All => (),
            Self::Word(_) => needs.search_key = true,
            Self::Term(Term {
                period: Some(_), ..
            }) => needs.listens = true,
            Self::Term(term) => term.field.add_needs(needs),
            Self::Has(field) => field.add_needs(needs),
            Self::Is(IsFlag::Favorite) => needs.favorites = true,
            Self::Is(IsFlag::FavoriteAlbum) => needs.favorite_albums = true,
            Self::Is(IsFlag::FavoriteWork) => needs.favorite_works = true,
            Self::Is(IsFlag::Missing) => (),
            Self::Is(IsFlag::Tagged(_)) => needs.fields = true,
            Self::Not(node) => node.add_needs(needs),
            Self::And(nodes) | Self::Or(nodes) => {
                for node in nodes {
                    node.add_needs(needs);
                }
            }
        }
    }

    fn resolve_dates(&mut self, now: i64) {
        match self {
            Self::Term(term) => {
                if let Test::Dates(range) = &mut term.test {
                    *range = range.at(now);
                }
                if let Some(period) = &mut term.period {
                    period.since = Some(period.span.since(now));
                }
            }
            Self::Not(node) => node.resolve_dates(now),
            Self::And(nodes) | Self::Or(nodes) => {
                for node in nodes {
                    node.resolve_dates(now);
                }
            }
            _ => (),
        }
    }
}

// A field with a value to compare its values with, e.g. `year:<1970`
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Term {
    field: Field,
    // The time `plays@-26w:` counts the plays in, the only field with one
    period: Option<Period>,
    op: Op,
    // The value as it was typed, which a rule is written back with
    raw: String,
    test: Test,
}

// The time back from when a query is matched that `plays@` counts the plays
// in, see `Span::of_plays()`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Period {
    span: Span,
    // When it starts, once it's worked out for a match, see `Query::at()`
    since: Option<i64>,
}

impl Period {
    fn new(span: Span) -> Self {
        Self { span, since: None }
    }

    // When it starts, at `now` unless it's worked out
    fn since(self, now: i64) -> i64 {
        self.since.unwrap_or_else(|| self.span.since(now))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    // `:`, which contains for text, and is equal for numbers
    Contains,
    // `=` or `==`
    Equals,
    Less,
    LessOrEqual,
    Greater,
    GreaterOrEqual,
}

impl Op {
    fn text(self) -> &'static str {
        match self {
            Self::Contains => "",
            Self::Equals => "=",
            Self::Less => "<",
            Self::LessOrEqual => "<=",
            Self::Greater => ">",
            Self::GreaterOrEqual => ">=",
        }
    }
}

// What a term compares a field's values with
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Test {
    // A value contains the text, which is folded
    Contains(String),
    // A value is the text
    Equals(String),
    // A value is in the range, for numbers and lengths
    Numbers(NumberRange),
    Dates(DateRange),
    Catalog(CatalogTest),
    Path(PathTest),
}

// Where a field's values come from
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    // The lines of the track's fields with these codes, see `FieldParts`
    Tags(&'static [FieldCode]),
    // The path that's shown
    Path,
    // When the track was added to the library, how many times it was
    // played, when it was last heard, and when it was marked a favorite,
    // which the `Candidate` has
    Added,
    Plays,
    Played,
    Favorited,
}

// What a field's values are
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Text,
    Number,
    // In whole seconds, written as `3:30` or `5min`
    Duration,
    Date,
    Catalog,
    Path,
}

// The fields a search can look into; their names stay in English, so that
// searches and rules are the same in every language
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Field {
    Title,
    Artist,
    AlbumArtist,
    Album,
    Composer,
    Lyricist,
    Arranger,
    Performer,
    Conductor,
    Ensemble,
    Soloist,
    Role,
    People,
    Work,
    Movement,
    Collection,
    Form,
    Key,
    Composed,
    Catalog,
    Genre,
    Grouping,
    Label,
    CatalogNumber,
    ReleaseType,
    Media,
    Format,
    MusicBrainzId,
    Path,
    Year,
    Disc,
    Track,
    Recorded,
    Original,
    Released,
    Length,
    SampleRate,
    BitDepth,
    Bitrate,
    Channels,
    // Not from the tags, but from the library and the play stats
    Added,
    Plays,
    Played,
    Favorited,
}

impl Field {
    pub(crate) const ALL: [Self; 44] = [
        Self::Title,
        Self::Artist,
        Self::AlbumArtist,
        Self::Album,
        Self::Composer,
        Self::Lyricist,
        Self::Arranger,
        Self::Performer,
        Self::Conductor,
        Self::Ensemble,
        Self::Soloist,
        Self::Role,
        Self::People,
        Self::Work,
        Self::Movement,
        Self::Collection,
        Self::Form,
        Self::Key,
        Self::Composed,
        Self::Catalog,
        Self::Genre,
        Self::Grouping,
        Self::Label,
        Self::CatalogNumber,
        Self::ReleaseType,
        Self::Media,
        Self::Format,
        Self::MusicBrainzId,
        Self::Path,
        Self::Year,
        Self::Disc,
        Self::Track,
        Self::Recorded,
        Self::Original,
        Self::Released,
        Self::Length,
        Self::SampleRate,
        Self::BitDepth,
        Self::Bitrate,
        Self::Channels,
        Self::Added,
        Self::Plays,
        Self::Played,
        Self::Favorited,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Artist => "artist",
            Self::AlbumArtist => "albumartist",
            Self::Album => "album",
            Self::Composer => "composer",
            Self::Lyricist => "lyricist",
            Self::Arranger => "arranger",
            Self::Performer => "performer",
            Self::Conductor => "conductor",
            Self::Ensemble => "ensemble",
            Self::Soloist => "soloist",
            Self::Role => "role",
            Self::People => "people",
            Self::Work => "work",
            Self::Movement => "movement",
            Self::Collection => "collection",
            Self::Form => "form",
            Self::Key => "key",
            Self::Composed => "composed",
            Self::Catalog => "catalog",
            Self::Genre => "genre",
            Self::Grouping => "grouping",
            Self::Label => "label",
            Self::CatalogNumber => "catno",
            Self::ReleaseType => "releasetype",
            Self::Media => "media",
            Self::Format => "format",
            Self::MusicBrainzId => "mbid",
            Self::Path => "path",
            Self::Year => "year",
            Self::Disc => "disc",
            Self::Track => "track",
            Self::Recorded => "recorded",
            Self::Original => "original",
            Self::Released => "released",
            Self::Length => "length",
            Self::SampleRate => "samplerate",
            Self::BitDepth => "bitdepth",
            Self::Bitrate => "bitrate",
            Self::Channels => "channels",
            Self::Added => "added",
            Self::Plays => "plays",
            Self::Played => "played",
            Self::Favorited => "favorited",
        }
    }

    // The syntax that brought in the field's name, see `SYNTAX_VERSION`:
    // the one that added the field, or the one that renamed it, whose old
    // name goes in `OLD_NAMES`
    const fn since(self) -> u32 {
        match self {
            Self::Catalog => 2,
            Self::Title
            | Self::Artist
            | Self::AlbumArtist
            | Self::Album
            | Self::Composer
            | Self::Lyricist
            | Self::Arranger
            | Self::Performer
            | Self::Conductor
            | Self::Ensemble
            | Self::Soloist
            | Self::Role
            | Self::People
            | Self::Work
            | Self::Movement
            | Self::Collection
            | Self::Form
            | Self::Key
            | Self::Composed
            | Self::Genre
            | Self::Grouping
            | Self::Label
            | Self::CatalogNumber
            | Self::ReleaseType
            | Self::Media
            | Self::Format
            | Self::MusicBrainzId
            | Self::Path
            | Self::Year
            | Self::Disc
            | Self::Track
            | Self::Recorded
            | Self::Original
            | Self::Released
            | Self::Length
            | Self::SampleRate
            | Self::BitDepth
            | Self::Bitrate
            | Self::Channels
            | Self::Added
            | Self::Plays
            | Self::Played
            | Self::Favorited => 1,
        }
    }

    // The names that fields had before a syntax renamed them, each with the
    // syntax that brought it in, as a name that's renamed again needs the
    // syntax that gave it. They're still read, in rules and searches alike,
    // as a rule saved before keeps its text until it's edited, but never
    // written or hinted
    const OLD_NAMES: [(&'static str, Self, u32); 1] = [("catalogue", Self::Catalog, 1)];

    // A field by its name, or by one of its `OLD_NAMES`, ignoring ASCII
    // case
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::named(name).map(|(field, _)| field)
    }

    // A field as `from_name()` finds it, with the syntax that brought in
    // the name it goes by
    fn named(name: &str) -> Option<(Self, u32)> {
        Self::ALL
            .into_iter()
            .find(|field| field.name().eq_ignore_ascii_case(name))
            .map(|field| (field, field.since()))
            .or_else(|| {
                Self::OLD_NAMES
                    .into_iter()
                    .find(|(old, _, _)| old.eq_ignore_ascii_case(name))
                    .map(|(_, field, since)| (field, since))
            })
    }

    pub(crate) fn kind(self) -> Kind {
        match self {
            Self::Catalog => Kind::Catalog,
            Self::Path => Kind::Path,
            Self::Disc
            | Self::Track
            | Self::SampleRate
            | Self::BitDepth
            | Self::Bitrate
            | Self::Channels
            | Self::Plays => Kind::Number,
            Self::Length => Kind::Duration,
            Self::Year
            | Self::Composed
            | Self::Recorded
            | Self::Original
            | Self::Released
            | Self::Added
            | Self::Played
            | Self::Favorited => Kind::Date,
            _ => Kind::Text,
        }
    }

    // Where its values come from: the lines of the fields, or what the
    // `Candidate` has that isn't in the tags
    pub(crate) fn source(self) -> Source {
        use FieldCode as C;
        let codes: &'static [FieldCode] = match self {
            Self::Title => &[C::Title],
            Self::Artist => &[C::Artist],
            Self::AlbumArtist => &[C::AlbumArtist],
            Self::Album => &[C::Album],
            Self::Composer => &[C::Composer],
            Self::Lyricist => &[C::Lyricist],
            Self::Arranger => &[C::Arranger],
            Self::Performer => &[C::Performer],
            Self::Conductor => &[C::Conductor],
            Self::Ensemble => &[C::Ensemble],
            Self::Soloist => &[C::Soloist],
            Self::Role => &[C::Role],
            Self::People => &[
                C::Artist,
                C::AlbumArtist,
                C::Composer,
                C::Lyricist,
                C::Arranger,
                C::Performer,
            ],
            Self::Work => &[C::Work],
            Self::Movement => &[C::Movement],
            Self::Collection => &[C::Collection],
            Self::Form => &[C::Form],
            Self::Key => &[C::Key],
            Self::Composed => &[C::Composed],
            Self::Catalog => &[C::Catalog],
            Self::Genre => &[C::Genre],
            Self::Grouping => &[C::Grouping],
            Self::Label => &[C::Label],
            Self::CatalogNumber => &[C::CatalogNumber],
            Self::ReleaseType => &[C::ReleaseType],
            Self::Media => &[C::Media],
            Self::Format => &[C::Format],
            Self::MusicBrainzId => &[C::MusicBrainzId],
            Self::Path => return Source::Path,
            Self::Year => &[C::Year],
            Self::Disc => &[C::Disc],
            Self::Track => &[C::Track],
            Self::Recorded => &[C::Recorded],
            Self::Original => &[C::Original],
            Self::Released => &[C::Released],
            Self::Length => &[C::Length],
            Self::SampleRate => &[C::SampleRate],
            Self::BitDepth => &[C::BitDepth],
            Self::Bitrate => &[C::Bitrate],
            Self::Channels => &[C::Channels],
            Self::Added => return Source::Added,
            Self::Plays => return Source::Plays,
            Self::Played => return Source::Played,
            Self::Favorited => return Source::Favorited,
        };
        Source::Tags(codes)
    }

    // A search with a field of numbers, for the problem of one that isn't
    // a number
    fn example(self) -> &'static str {
        match self {
            Self::Disc => "disc:2",
            Self::Track => "track:1..3",
            Self::SampleRate => "samplerate:>=96000",
            Self::BitDepth => "bitdepth:24",
            Self::Bitrate => "bitrate:>=256",
            Self::Channels => "channels:>2",
            Self::Plays => "plays:>=10",
            _ => "",
        }
    }

    fn add_needs(self, needs: &mut Needs) {
        match self.source() {
            Source::Tags(_) => needs.fields = true,
            Source::Path => needs.path = true,
            Source::Added => needs.added = true,
            Source::Plays | Source::Played => needs.stats = true,
            Source::Favorited => needs.favorites = true,
        }
    }

    // What the field looks into, for the help on the syntax
    pub(crate) fn description(self) -> String {
        match self {
            Self::Title => i18n("The title"),
            Self::Artist => i18n("The artist"),
            Self::AlbumArtist => i18n("The album artist"),
            Self::Album => i18n("The album, or its folder"),
            Self::Composer => i18n("The composers"),
            Self::Lyricist => i18n("The lyricists"),
            Self::Arranger => i18n("The arrangers"),
            Self::Performer => {
                i18n("The performers, with their roles, the conductors and the artists")
            }
            Self::Conductor => i18n("The conductors"),
            Self::Ensemble => i18n("The orchestras, choirs and other groups"),
            Self::Soloist => i18n("The soloists and other players"),
            Self::Role => i18n("What the performers play or sing, e.g. piano"),
            Self::People => i18n("Anyone credited, but not the titles"),
            Self::Work => i18n("The work, at every level, with its other names"),
            Self::Movement => i18n("The movement"),
            Self::Collection => i18n("The collection the work is in"),
            Self::Form => i18n("The kind of work, e.g. cantata or symphony"),
            Self::Key => i18n("The key of the work or its movement, e.g. B minor"),
            Self::Composed => i18n("When the work was composed, if MusicBrainz says"),
            Self::Catalog => {
                i18n("A catalog number of the work, e.g. bwv1047, or a range: bwv1046..1051")
            }
            Self::Genre => i18n("The genre"),
            Self::Grouping => i18n("The grouping"),
            Self::Label => i18n("The record label"),
            Self::CatalogNumber => i18n("The catalog number of the release"),
            Self::ReleaseType => i18n("The kind of release, e.g. live or compilation"),
            Self::Media => i18n("The medium, e.g. CD or vinyl"),
            Self::Format => i18n("The file format, e.g. FLAC"),
            Self::MusicBrainzId => i18n("A MusicBrainz id"),
            Self::Path => {
                i18n("The folders and the file, from the start of a name, or of the whole path")
            }
            Self::Year => i18n(
                "When it was recorded, or else first released, or else released, as the Recorded sort goes",
            ),
            Self::Disc => i18n("The disc number"),
            Self::Track => i18n("The track number"),
            Self::Recorded => {
                i18n("When it was recorded, if the tags say; year: goes on to the other dates")
            }
            Self::Original => i18n("When it was first released, if the tags say"),
            Self::Released => {
                i18n("When this release came out: its release date, or else the Date tag")
            }
            Self::Length => i18n("How long it is, e.g. >10min or 3:00..5:00"),
            Self::SampleRate => i18n("The sample rate, in Hz"),
            Self::BitDepth => i18n("The bit depth"),
            Self::Bitrate => i18n("The bitrate, in kbps"),
            Self::Channels => i18n("The number of channels"),
            Self::Added => i18n("When it was added to the library"),
            Self::Plays => i18n(
                "How many times it was played, all time; plays@-26w: counts the plays of the last 26 weeks, or of another time up to a year",
            ),
            Self::Played => i18n("When it was last listened to, for 30 seconds or more"),
            Self::Favorited => i18n("When it was marked with the heart"),
        }
    }
}

// What `is:` can test
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum IsFlag {
    Favorite,
    // In a favorite album
    FavoriteAlbum,
    // A part of a favorite work, or of a work with a favorite recording,
    // where a work and those the Works page lists under it are one, see
    // `WorkListings`
    FavoriteWork,
    // A flag the fields keep, see `FieldCode::Is`
    Tagged(Flag),
    // A track whose file is gone, in the queue
    Missing,
}

impl IsFlag {
    pub(crate) const ALL: [Self; 9] = [
        Self::Favorite,
        Self::FavoriteAlbum,
        Self::FavoriteWork,
        Self::Tagged(Flag::Movement),
        Self::Tagged(Flag::Arrangement),
        Self::Tagged(Flag::Live),
        Self::Tagged(Flag::Partial),
        Self::Tagged(Flag::Lossless),
        Self::Missing,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Favorite => "favorite",
            Self::FavoriteAlbum => "favorite-album",
            Self::FavoriteWork => "favorite-work",
            Self::Tagged(flag) => flag.name(),
            Self::Missing => "missing",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|flag| flag.name().eq_ignore_ascii_case(name))
    }

    // The syntax that brought in its name, see `SYNTAX_VERSION`
    const fn since(self) -> u32 {
        match self {
            Self::Favorite
            | Self::FavoriteAlbum
            | Self::FavoriteWork
            | Self::Tagged(
                Flag::Movement | Flag::Arrangement | Flag::Live | Flag::Partial | Flag::Lossless,
            )
            | Self::Missing => 1,
        }
    }

    pub(crate) fn description(self) -> String {
        match self {
            Self::Favorite => i18n("Tracks marked with the heart"),
            Self::FavoriteAlbum => i18n("Tracks of albums marked with the heart"),
            Self::FavoriteWork => i18n(
                "Tracks of works marked with the heart, or of their marked recordings, with the arrangements listed under them",
            ),
            Self::Tagged(Flag::Movement) => i18n("Movements of a larger work"),
            Self::Tagged(Flag::Arrangement) => i18n("Arrangements of another work"),
            Self::Tagged(Flag::Live) => i18n("Live recordings"),
            Self::Tagged(Flag::Partial) => i18n("Recordings of part of a work"),
            Self::Tagged(Flag::Lossless) => i18n("Files in a lossless format"),
            Self::Missing => i18n("Tracks whose files are gone"),
        }
    }
}

// How smart playlists will choose and order their tracks, written in the
// rule; a search ignores them
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Directives {
    pub(crate) sort: Vec<SortKey>,
    // The order to choose tracks in for the limit, if it isn't `sort`
    pub(crate) pick: Vec<SortKey>,
    // At most so many units for each value of a key, e.g.
    // `per:composer=2`, as they're picked, before the limit
    pub(crate) per: Option<Per>,
    pub(crate) limit: Option<Limit>,
    // A saved rule always writes it out, so that the default could change
    // without changing what a saved rule means
    pub(crate) by: Unit,
}

impl Directives {
    // The keys of `sort:` and `pick:`
    pub(crate) fn keys(&self) -> impl Iterator<Item = &SortKey> {
        self.sort.iter().chain(&self.pick)
    }

    // Whether the rule keeps some of the units it matches, rather than
    // all, so that a newcomer could push another one out: with `limit:`,
    // or with `per:`
    pub(crate) fn is_limited(&self) -> bool {
        self.limit.is_some() || self.per.is_some()
    }
}

// The most units for each value of a key, see `Directives::per`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Per {
    pub(crate) key: PerKey,
    pub(crate) count: u32,
}

// The most a `per:` can keep of each value
const MAX_PER: u32 = 1000;

impl Per {
    // As `per:` takes it: a key, and how many with `=`, one without
    fn from_text(text: &str) -> Option<Self> {
        let (name, count) = match text.split_once('=') {
            Some((name, count)) => (name, count.parse().ok()?),
            None => (text, 1),
        };
        let key = PerKey::from_name(name)?;
        (1..=MAX_PER)
            .contains(&count)
            .then_some(Self { key, count })
    }

    fn text(self) -> String {
        match self.count {
            1 => self.key.name().to_string(),
            count => format!("{}={count}", self.key.name()),
        }
    }
}

// What `per:` counts the units by: the first artist, album artist or
// composer of a unit's first track, or its album or its work, as the
// library tells them apart
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PerKey {
    Artist,
    AlbumArtist,
    Composer,
    Album,
    Work,
}

impl PerKey {
    const ALL: [Self; 5] = [
        Self::Artist,
        Self::AlbumArtist,
        Self::Composer,
        Self::Album,
        Self::Work,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Artist => "artist",
            Self::AlbumArtist => "albumartist",
            Self::Composer => "composer",
            Self::Album => "album",
            Self::Work => "work",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|key| key.name().eq_ignore_ascii_case(name))
    }

    // The syntax that brought in its name, see `SYNTAX_VERSION`
    const fn since(self) -> u32 {
        match self {
            Self::Artist | Self::AlbumArtist | Self::Composer | Self::Album | Self::Work => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SortKey {
    pub(crate) by: SortBy,
    pub(crate) descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SortBy {
    // The queue's sorts, see `audio::SortKey`: the dates go by the albums'
    // dates, with their fallbacks, as the Sort menu's sorts of the same
    // names do, not by each track's own date, as their fields would
    Album,
    Artist,
    Composer,
    Title,
    Date(DateKind),
    FileName,
    // Only as the last key, and without "-", see `is_random()`
    Random,
    // The queue's shuffle, by the play stats
    Shuffle,
    // A field with numbers, lengths or dates, other than those of the
    // albums
    Field(Field),
    // The plays of a time back from now, as `plays@-26w`
    PlaysSince(Span),
}

impl SortBy {
    pub(crate) const NAMED: [Self; 10] = [
        Self::Album,
        Self::Artist,
        Self::Composer,
        Self::Title,
        Self::Date(DateKind::Recorded),
        Self::Date(DateKind::OriginalRelease),
        Self::Date(DateKind::Released),
        Self::FileName,
        Self::Random,
        Self::Shuffle,
    ];

    pub(crate) fn name(self) -> Cow<'static, str> {
        Cow::Borrowed(match self {
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Composer => "composer",
            Self::Title => "title",
            Self::Date(DateKind::Recorded) => "recorded",
            Self::Date(DateKind::OriginalRelease) => "original",
            Self::Date(DateKind::Released) => "released",
            Self::FileName => "file-name",
            Self::Random => "random",
            Self::Shuffle => "shuffle",
            Self::Field(field) => field.name(),
            Self::PlaysSince(span) => {
                return Cow::Owned(format!("{}@{}", Field::Plays.name(), span.text()));
            }
        })
    }

    // A key by its name, with the syntax that brought in the name, which
    // for a field is the field's, as it may go by an old name
    fn from_name(name: &str) -> Option<(Self, u32)> {
        if let Some((field, span)) = name.split_once('@') {
            return field
                .eq_ignore_ascii_case(Field::Plays.name())
                .then(|| Span::of_plays(span).map(Self::PlaysSince))
                .flatten()
                .map(|by| (by, by.since()));
        }
        Self::NAMED
            .into_iter()
            .find(|by| by.name().eq_ignore_ascii_case(name))
            .map(|by| (by, by.since()))
            // As `year:` goes on to the dates the Recorded sort goes by
            .or_else(|| {
                name.eq_ignore_ascii_case(Field::Year.name())
                    .then_some((Self::Date(DateKind::Recorded), Field::Year.since()))
            })
            .or_else(|| {
                Field::named(name)
                    .filter(|(field, _)| {
                        matches!(field.kind(), Kind::Number | Kind::Duration | Kind::Date)
                    })
                    .map(|(field, since)| (Self::Field(field), since))
            })
    }

    // The syntax that brought in its name, see `SYNTAX_VERSION`
    const fn since(self) -> u32 {
        match self {
            Self::Album
            | Self::Artist
            | Self::Composer
            | Self::Title
            | Self::Date(DateKind::Recorded | DateKind::OriginalRelease | DateKind::Released)
            | Self::FileName
            | Self::Random
            | Self::Shuffle => 1,
            Self::Field(field) => field.since(),
            Self::PlaysSince(_) => Field::Plays.since(),
        }
    }

    // Whether it's an order with nothing left for a key after it to
    // order, and no other way round
    pub(crate) fn is_random(self) -> bool {
        matches!(self, Self::Random | Self::Shuffle)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Limit {
    // Units, see `Unit`
    Count(u32),
    // In seconds
    Duration(u64),
}

// What `pick`, `limit` and `sort` move as one. A recording of a work is
// what the Works page counts as one, and a track that isn't part of a
// work is a unit of its own, under `Work` and `WholeWork` alike
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Unit {
    // The matching tracks of a recording of a work, together and in order
    #[default]
    Work,
    // The matching tracks of an album
    Album,
    Track,
    // The albums and the recordings that have a matching track, with all
    // their tracks, as the Albums and Works pages play them
    WholeAlbum,
    WholeWork,
}

impl Unit {
    pub(crate) const ALL: [Self; 5] = [
        Self::Work,
        Self::Album,
        Self::Track,
        Self::WholeAlbum,
        Self::WholeWork,
    ];

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Album => "album",
            Self::Track => "track",
            Self::WholeAlbum => "whole-album",
            Self::WholeWork => "whole-work",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|unit| unit.name().eq_ignore_ascii_case(name))
    }

    // The syntax that brought in its name, see `SYNTAX_VERSION`
    const fn since(self) -> u32 {
        match self {
            Self::Work | Self::Album | Self::Track | Self::WholeAlbum | Self::WholeWork => 1,
        }
    }

    // What it takes as one, for the help on the syntax
    pub(crate) fn description(self) -> String {
        match self {
            Self::Work => i18n(
                "The matching tracks of a recording of a work, together, and each other track on its own; without by:, this is what a rule takes",
            ),
            Self::Album => i18n("The matching tracks of an album, together"),
            Self::Track => i18n("Each matching track on its own"),
            Self::WholeAlbum => i18n("The albums with a matching track, with all their tracks"),
            Self::WholeWork => i18n(
                "The recordings of works with a matching track, with all their tracks, as the Works page plays them",
            ),
        }
    }
}

// The directives, by name
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Directive {
    Sort,
    Pick,
    Per,
    Limit,
    By,
}

impl Directive {
    const ALL: [Self; 5] = [Self::Sort, Self::Pick, Self::Per, Self::Limit, Self::By];

    fn name(self) -> &'static str {
        match self {
            Self::Sort => "sort",
            Self::Pick => "pick",
            Self::Per => "per",
            Self::Limit => "limit",
            Self::By => "by",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|directive| directive.name().eq_ignore_ascii_case(name))
    }

    // The syntax that brought in its name, see `SYNTAX_VERSION`
    const fn since(self) -> u32 {
        match self {
            Self::Sort | Self::Pick | Self::Per | Self::Limit | Self::By => 1,
        }
    }
}

// Something wrong with a search, or worth knowing, at a place in its text
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Problem {
    // In bytes of the text
    pub(crate) span: Range<usize>,
    pub(crate) kind: ProblemKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ProblemKind {
    // Errors in a search and in a rule
    NotANumber(Field),
    NotADate(Field),
    NotALength(Field),
    NotACatalogNumber,
    CantCompare(Field),
    ReversedRange,
    UnknownFlag(String),
    UnknownField(String),
    FieldInGroup,
    // `field::`, for regular expressions later
    Reserved,
    // `composer:=""`, which a search would print as a rule that can't be
    // saved
    EqualsEmpty(Field),
    // Hints in a search, errors in a rule
    LoneBang,
    NoFieldToCompare,
    DidYouMean { typed: String, field: &'static str },
    TooDeep,
    // Only in a search
    DirectiveInSearch,
    // Only in a rule
    NotAField(String),
    Incomplete,
    ReservedCharacter(char),
    // A `"` that doesn't open a phrase, as in `12"`
    QuoteInWord,
    BadDirective(&'static str),
    // A directive under a "-", NOT or OR
    NestedDirective,
    // `is:missing`, which is never true of the library's tracks, and is
    // kept free to mean something there later
    MissingInRule,
    // A time after `plays@` that isn't one, or is longer than a year, and a
    // time after another field, which only `plays@` takes
    BadPeriod,
    PeriodNotTaken(Field),
}

impl Problem {
    // Whether the query can't be used: a search with an error matches
    // nothing, and a rule with one can't be saved
    pub(crate) fn is_error(&self, mode: Mode) -> bool {
        use ProblemKind as K;
        match &self.kind {
            K::NotANumber(_)
            | K::NotADate(_)
            | K::NotALength(_)
            | K::NotACatalogNumber
            | K::CantCompare(_)
            | K::ReversedRange
            | K::UnknownFlag(_)
            | K::UnknownField(_)
            | K::FieldInGroup
            | K::Reserved
            | K::EqualsEmpty(_)
            | K::BadPeriod
            | K::PeriodNotTaken(_) => true,
            K::LoneBang | K::NoFieldToCompare | K::DidYouMean { .. } | K::TooDeep => {
                mode == Mode::Rule
            }
            K::DirectiveInSearch => false,
            K::NotAField(_)
            | K::Incomplete
            | K::ReservedCharacter(_)
            | K::QuoteInWord
            | K::BadDirective(_)
            | K::NestedDirective
            | K::MissingInRule => true,
        }
    }

    // What to tell the user. The names of fields and the syntax stay in
    // English, as they're typed
    pub(crate) fn message(&self) -> String {
        use ProblemKind as K;
        let field_name = |field: &Field| format!("{}:", field.name());
        match &self.kind {
            // Translators: `{field}` and `{example}` must be left unmodified;
            // they're expanded to the name of a field of the search, e.g.
            // "year:", and to a search with it, e.g. "year:1960..1969"
            K::NotANumber(field) => i18n_k(
                "{field} takes a number, e.g. {example}",
                &[("field", &field_name(field)), ("example", field.example())],
            ),
            // Translators: `{field}` must be left unmodified; it's expanded
            // to the name of a field of the search, e.g. "released:". The
            // examples are the syntax, and stay as they are
            K::NotADate(field) => i18n_k(
                "{field} takes a date, e.g. {field}2026-10 or {field}-30d for the last 30 days",
                &[("field", &field_name(field))],
            ),
            // Translators: `{field}` must be left unmodified; it's expanded
            // to the name of a field of the search, e.g. "length:"
            K::NotALength(field) => i18n_k(
                "{field} takes a length, e.g. {field}3:30 or {field}>10min",
                &[("field", &field_name(field))],
            ),
            K::NotACatalogNumber => i18n(
                "catalog: takes a catalog number, e.g. catalog:bwv1047, catalog:op27 or catalog:bwv",
            ),
            // Translators: `{field}` must be left unmodified; it's expanded
            // to the name of a field of the search, e.g. "title:"
            K::CantCompare(field) => i18n_k(
                "{field} can't be compared with < or >",
                &[("field", &field_name(field))],
            ),
            K::ReversedRange => i18n("A range goes from the smaller value to the larger one"),
            // Translators: `{value}` must be left unmodified; it's expanded
            // to what was typed after "is:". The names after "is:" stay as
            // they are
            K::UnknownFlag(value) => i18n_k(
                "is:{value} isn't known; is: takes favorite, favorite-album, favorite-work, movement, arrangement, live, partial, lossless or missing",
                &[("value", value)],
            ),
            // Translators: `{value}` must be left unmodified; it's expanded
            // to what was typed after "has:"
            K::UnknownField(value) => i18n_k(
                "has:{value} isn't known; has: takes the name of a field, e.g. has:composer",
                &[("value", value)],
            ),
            K::FieldInGroup => i18n("A field can't go inside the parentheses of another field"),
            K::Reserved => i18n("“::” is kept for regular expressions, which aren't supported yet"),
            K::LoneBang => i18n("To leave tracks out, put “-” before a word, e.g. -live"),
            K::NoFieldToCompare => {
                i18n("Comparing needs a field, e.g. year:>2000; this is searched as text")
            }
            // Translators: `{typed}` and `{field}` must be left unmodified;
            // they're expanded to what was typed, e.g. "composr:", and to the
            // name of a field of the search, e.g. "composer:"
            K::DidYouMean { typed, field } => i18n_k(
                "{typed}: isn't a field, and is searched as text; did you mean {field}:?",
                &[("typed", typed), ("field", field)],
            ),
            K::TooDeep => {
                i18n("Too many parentheses inside each other; the inner ones are ignored")
            }
            K::DirectiveInSearch => {
                i18n("sort:, pick:, per:, limit: and by: don't apply to searches")
            }
            // Translators: `{name}` must be left unmodified; it's expanded
            // to what was typed before a colon, e.g. "composr"
            K::NotAField(name) => i18n_k("{name}: isn't a field", &[("name", name)]),
            K::Incomplete => i18n("This isn't finished"),
            // Translators: `{character}` must be left unmodified; it's
            // expanded to a character such as "*"
            K::ReservedCharacter(character) => i18n_k(
                "Put a value with “{character}” in quotes",
                &[("character", &character.to_string())],
            ),
            // Translators: the example is the syntax, and stays as it is
            K::QuoteInWord => i18n(
                "Quotes go around a phrase; to search for a quote, put a backslash before it in a phrase, e.g. \"12\\\" single\"",
            ),
            // Translators: `{field}` must be left unmodified; it's expanded
            // to the name of a field of the search, e.g. "composer"
            K::EqualsEmpty(field) => i18n_k(
                "To find tracks without a value, use -has:{field}",
                &[("field", field.name())],
            ),
            K::BadDirective(directive) => match *directive {
                "sort" | "pick" => i18n(
                    "sort: and pick: take a field with numbers or dates, album, artist, composer, title or file-name; random and shuffle only go last, without “-”",
                ),
                "limit" => i18n("limit: takes a number, or a length, e.g. limit:100 or limit:2h"),
                "per" => i18n(
                    "per: takes artist, albumartist, composer, album or work, and how many of each, e.g. per:composer=2",
                ),
                _ => i18n("by: takes work, album, track, whole-work or whole-album"),
            },
            // Translators: the names and the words in capitals are the
            // syntax, and stay as they are
            K::NestedDirective => i18n(
                "sort:, pick:, per:, limit: and by: apply to the whole smart playlist, so they can't be after “-” or NOT, or among terms with OR",
            ),
            K::MissingInRule => i18n(
                "is:missing finds the queue's tracks whose files are gone, and a smart playlist only finds tracks in the library",
            ),
            // Translators: the examples are the syntax, and stay as they are
            K::BadPeriod => i18n(
                "plays@ takes a time back from now of a year at most, e.g. plays@-26w:>=3 or plays@-1y:1..",
            ),
            // Translators: `{field}` must be left unmodified; it's expanded
            // to the name of a field of the search, e.g. "played"
            K::PeriodNotTaken(field) => i18n_k(
                "Only plays@ takes a time, e.g. plays@-26w:>=3; {field}@ doesn't",
                &[("field", field.name())],
            ),
        }
    }
}

#[cfg(test)]
mod tests;
