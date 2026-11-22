// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The help on the search syntax, from the main menu, from the line under a
// search that has a problem, and from the editor of smart playlists. It's
// made from the fields, flags and units of `search_query`, so that it lists
// all of them, and none that isn't there. The syntax itself, as in
// "composer:", stays in English, as it's typed

use adw::prelude::*;
use gtk::glib;

use crate::{
    i18n::{i18n, i18n_k},
    search_query::{Field, IsFlag, SortBy, Unit},
};

// The keys `sort:` takes by name, apart from the random orders, which have
// a line of their own
fn sort_keys() -> String {
    SortBy::NAMED
        .into_iter()
        .filter(|by| !matches!(by, SortBy::Random | SortBy::Shuffle))
        .map(SortBy::name)
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn show(parent: &impl IsA<gtk::Widget>) {
    let page = adw::PreferencesPage::new();
    page.add(&group(
        &i18n("Words"),
        Some(&i18n(
            "A search finds the tracks with every word in their tags, ignoring case and accents",
        )),
        &[
            ("bach cantata", i18n("Both words, anywhere in the tags")),
            ("\"ach gott\"", i18n("A phrase, as it's written")),
            (
                "\"12\\\" version\"",
                i18n("A quote in a phrase, with a backslash before it; inside a word, as in 12\", a quote is searched for as it is"),
            ),
            ("bach OR handel", i18n("Either word")),
            ("-live", i18n("Leaves out the tracks with a word; NOT live does the same")),
            (
                "(bach OR handel) cantata",
                i18n("Parentheses group words; without them, words next to each other go together before OR"),
            ),
        ],
    ));
    page.add(&group(
        &i18n("Fields"),
        Some(&i18n(
            "A field looks into one tag, e.g. composer:bach. composer:=… is the whole name; year:<1970, year:>=1960 and year:1960..1969 compare; composer:(bach OR handel) looks for either; -composer:bach or composer:!=bach leaves out",
        )),
        &Field::ALL
            .iter()
            .map(|field| (format!("{}:", field.name()), field.description()))
            .collect::<Vec<_>>(),
    ));
    page.add(&group(
        &i18n("Dates"),
        None,
        &[
            (
                "released:2026",
                i18n("A year, a month (2026-10) or a day (2026-10-31)"),
            ),
            (
                "released:-30d",
                i18n("In the last 30 days; -2w is two weeks, -6m six months, -1y a year"),
            ),
            ("recorded:<1960", i18n("Before a date; > is after it")),
            ("released:2020..2025", i18n("From one date to another")),
            (
                "plays@-26w:>=3",
                i18n("Played 3 times or more in the last 26 weeks; the time goes back a year at most, and sort:-plays@-26w sorts by it"),
            ),
        ],
    ));
    page.add(&group(
        &i18n("Flags"),
        None,
        &IsFlag::ALL
            .iter()
            .map(|flag| (format!("is:{}", flag.name()), flag.description()))
            .chain([(
                "has:composer".to_string(),
                i18n("Tracks with a value in a field; -has:composer, without"),
            )])
            .collect::<Vec<_>>(),
    ));
    page.add(&group(
        &i18n("Smart Playlists"),
        Some(&i18n(
            "In the rule of a smart playlist, these choose the tracks and their order; a search ignores them",
        )),
        &[
            (
                "sort:album".to_string(),
                i18n_k(
                    // Translators: `{keys}` must be left unmodified; it is
                    // expanded to the names of the keys, which stay in
                    // English, as they're typed: "album, artist, composer, …"
                    "The order the tracks play in: by {keys}, or a field with numbers, lengths or dates, e.g. sort:plays",
                    &[("keys", &sort_keys())],
                ),
            ),
            (
                "sort:-added,album".to_string(),
                i18n("“-” reverses a key, and a key after a comma orders the tracks that the keys before it leave tied"),
            ),
            (
                "sort:shuffle".to_string(),
                i18n("The shuffle's order, which goes by what you've heard; sort:random is any order. Either must be the last key"),
            ),
            (
                "pick:-plays".to_string(),
                i18n("The order tracks are picked in for limit:, when it isn't the order they play in"),
            ),
            (
                "per:composer=2".to_string(),
                i18n("At most 2 of what by: takes as one for each composer, as they're picked; per:artist, per:albumartist, per:album and per:work go by those"),
            ),
            (
                "limit:20".to_string(),
                i18n("At most 20 of what by: takes as one, e.g. 20 albums with by:album; limit:2h is two hours of them"),
            ),
        ]
        .into_iter()
        .chain(
            Unit::ALL
                .iter()
                .map(|unit| (format!("by:{}", unit.name()), unit.description())),
        )
        .collect::<Vec<_>>(),
    ));

    let header = adw::HeaderBar::new();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&page));

    let dialog = adw::Dialog::builder()
        .title(i18n("Search Syntax"))
        .content_width(560)
        .content_height(640)
        .child(&toolbar)
        .build();
    dialog.present(Some(parent));
}

// A group of rows, each the syntax as its title and what it does as its
// subtitle, which screen readers say in that order. Like those of the rows,
// the title and the description of the group are markup, so the "<" of the
// syntax, or a translation's "&", would leave them empty
fn group(
    title: &str,
    description: Option<&str>,
    rows: &[(impl AsRef<str>, String)],
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(glib::markup_escape_text(title))
        .build();
    if let Some(description) = description {
        group.set_description(Some(&glib::markup_escape_text(description)));
    }
    for (syntax, what) in rows {
        let row = adw::ActionRow::builder()
            .title(glib::markup_escape_text(syntax.as_ref()))
            .subtitle(glib::markup_escape_text(what))
            .build();
        group.add(&row);
    }
    group
}
