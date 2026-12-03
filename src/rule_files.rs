// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The smart playlists made by the user, a file for each in the playlists
// directory, next to the saved playlists, and named after the smart
// playlist, e.g. "Bach.rule". A file is JSON, as a rule can have quotes and
// backslashes, which lines of text would need an escaping of their own for:
//
//     {
//       "syntax": 1,
//       "rule": "composer:bach is:favorite-album sort:-added by:album"
//     }
//
// `rule` is the rule as `Query::to_text()` prints it, which reads back as
// the same query, and `syntax` the version of the search syntax it's
// written in. `description`, when the user gave one, says what the smart
// playlist is for, in place of the rule on its row, and `endless`, when
// it's true, that a rule with a limit picks more tracks once the queue it
// plays in is about to end. The file has no version of its own: the keys this version
// doesn't know are kept when it writes the file again, so that an older
// Dismas saving a rule doesn't lose what a newer one added, and a file in a
// newer syntax is left alone, as a newer `plays.db` is. Dismas is the only
// writer, and the file is the only place the rule is kept

use std::{
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

use gtk::{gio, glib, prelude::*};
use itertools::Itertools;
use log::warn;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::{
    i18n::i18n,
    playlists::{self, Kind},
    search_query::{Mode, Problem, Query, SYNTAX_VERSION},
    utils,
};

// The longest rule, in bytes of the text it's saved with. Every term of a
// rule is matched against every track of the library, and a rule is short
// enough to keep in a setting
const MAX_RULE_LEN: usize = 4 * 1024;

// The largest file that's read, or written: a rule is short, and so are the
// keys a later version may add. A file edited by hand can be anything
const MAX_FILE_SIZE: usize = 64 * 1024;

// The longest description, in characters, which shows on one line
pub(crate) const MAX_DESCRIPTION_LEN: usize = 200;

// A smart playlist's rule, as its file has it
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SmartRule {
    // The text of the rule. Dismas writes `Query::to_text()`, but a file
    // edited by hand can have anything, which then shows in the editor as
    // it is
    text: String,
    // What the smart playlist is for, in the user's words, see
    // `description_of()`
    description: Option<String>,
    // Whether the queue it plays in takes more of its tracks as it ends,
    // see `is_endless()`
    endless: bool,
    // The keys of the file that this version doesn't know, written back as
    // they are
    others: Map<String, Value>,
}

// Why a query can't be the rule of a smart playlist
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RuleError {
    // It has an error, see `Problem::is_error()`, or its text does when
    // it's read as a rule; printed, a query loses the terms with an error,
    // and would find more
    Problem,
    // Its text is longer than `MAX_RULE_LEN`
    TooLong,
}

// Why a smart playlist's file can't be used
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoadError {
    // Not there, or with a name that can't be a smart playlist's: it's gone
    Missing,
    // Not a regular file, too big, not JSON, or without a rule in a syntax
    // that's known, or a read that failed
    Unreadable,
    // Written by a newer Dismas, in a syntax this one doesn't know; it's
    // left as it is
    Newer,
}

impl SmartRule {
    pub(crate) fn new(query: &Query) -> Result<Self, RuleError> {
        Ok(Self {
            text: rule_text(query)?,
            description: None,
            endless: false,
            others: Map::new(),
        })
    }

    // The rule changed to another query, keeping its description and the
    // other keys of its file
    pub(crate) fn with_query(&self, query: &Query) -> Result<Self, RuleError> {
        Ok(Self {
            text: rule_text(query)?,
            ..self.clone()
        })
    }

    // With the description typed, see `description_of()`
    pub(crate) fn with_description(self, text: &str) -> Self {
        Self {
            description: description_of(text),
            ..self
        }
    }

    // The rule as the file has it, to show and to edit
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    // Whether its rule picks or sorts at random, so that it's another list
    // each time it's carried out, as for a copy kept in the export folder,
    // which a sync tool would send again each time
    pub(crate) fn picks_at_random(&self) -> bool {
        self.query()
            .is_ok_and(|query| query.directives().keys().any(|key| key.by.is_random()))
    }

    pub(crate) fn with_endless(self, endless: bool) -> Self {
        Self { endless, ..self }
    }

    // Whether the queue it plays in takes more of its tracks as it ends,
    // which only a rule with a limit does, see `Window::top_up_queue()`. A
    // rule without one put all its tracks in the queue, which Repeat All
    // plays again
    pub(crate) fn is_endless(&self) -> bool {
        self.endless
            && self
                .query()
                .is_ok_and(|query| query.directives().is_limited())
    }

    // The rule to carry out, or why it can't be, as when its file was
    // edited by hand
    pub(crate) fn query(&self) -> Result<Query, RuleError> {
        let query = Query::parse(&self.text, Mode::Rule);
        rule_text(&query).map(|_| query)
    }

    // What's wrong with the rule, to show where it would be, or none when
    // it can be carried out
    pub(crate) fn problem(&self) -> Option<String> {
        problem_of(&Query::parse(&self.text, Mode::Rule))
    }

    // One whose file has `text`, as one edited by hand
    #[cfg(test)]
    pub(crate) fn of_text(text: &str) -> Self {
        Self {
            text: text.to_string(),
            description: None,
            endless: false,
            others: Map::new(),
        }
    }
}

// A description as it's kept: on one line, without the spaces around it,
// and at most `MAX_DESCRIPTION_LEN` characters, as a file edited by hand
// can have anything; none when it's empty
fn description_of(text: &str) -> Option<String> {
    let line: String = text
        .split_whitespace()
        .join(" ")
        .chars()
        .take(MAX_DESCRIPTION_LEN)
        .collect();
    let line = line.trim_end();
    (!line.is_empty()).then(|| line.to_string())
}

// What's wrong with a query parsed as a rule, which keeps it from being
// saved or carried out, as the user is told of it
pub(crate) fn problem_of(query: &Query) -> Option<String> {
    match rule_text(query) {
        Ok(_) => None,
        Err(RuleError::TooLong) => Some(i18n("The rule is too long")),
        Err(RuleError::Problem) => Some(
            query
                .problems()
                .iter()
                .find(|problem| problem.is_error(Mode::Rule))
                .map_or_else(|| i18n("The rule has a problem"), Problem::message),
        ),
    }
}

// The text a query is saved with, or why it can't be. The text is read
// back as a rule too, as a query parsed as a search can print as a rule
// with an error, such as one with `is:missing`
fn rule_text(query: &Query) -> Result<String, RuleError> {
    if query.has_errors() {
        return Err(RuleError::Problem);
    }
    let text = query.to_text();
    if text.len() > MAX_RULE_LEN {
        Err(RuleError::TooLong)
    } else if Query::parse(&text, Mode::Rule).has_errors() {
        Err(RuleError::Problem)
    } else {
        Ok(text)
    }
}

// A smart playlist made by the user, as the Playlists page lists it
#[derive(Debug, PartialEq)]
pub(crate) struct Listed {
    pub(crate) name: String,
    pub(crate) rule: Result<SmartRule, LoadError>,
}

// The names of the smart playlists made by the user, in alphabetical
// order, or why they couldn't be listed, which isn't a listing without
// them, for what tidies up after those that are gone
pub(crate) fn read_names() -> std::io::Result<Vec<String>> {
    playlists::sorted_names_in(&playlists::data_dir(), Kind::SmartPlaylist)
}

// The smart playlists made by the user, in alphabetical order, with those
// whose file can't be used, so that they can be deleted
pub(crate) fn list() -> Vec<Listed> {
    list_in(&playlists::data_dir())
}

fn list_in(dir: &Path) -> Vec<Listed> {
    playlists::sorted_names_in(dir, Kind::SmartPlaylist)
        .unwrap_or_else(|e| {
            warn!("Unable to list the smart playlists: {e}");
            Vec::new()
        })
        .into_iter()
        .map(|name| Listed {
            rule: load_in(dir, &name),
            name,
        })
        .collect()
}

// What tells whether the files of the smart playlists made by the user
// changed since they were listed: their names, with each one's inode, size
// and modification time. Dismas writes a file through a new one, which has
// another inode, so each of its saves counts. None when a file's can't be
// read, as then nothing tells
#[derive(Debug, PartialEq)]
pub(crate) struct Stamps(Vec<(String, (u64, u64, SystemTime))>);

pub(crate) fn stamps() -> Option<Stamps> {
    stamps_in(&playlists::data_dir())
}

fn stamps_in(dir: &Path) -> Option<Stamps> {
    playlists::sorted_names_in(dir, Kind::SmartPlaylist)
        .ok()?
        .into_iter()
        .map(|name| {
            let metadata = std::fs::metadata(path_in(dir, &name)?).ok()?;
            let stamp = (metadata.ino(), metadata.len(), metadata.modified().ok()?);
            Some((name, stamp))
        })
        .collect::<Option<_>>()
        .map(Stamps)
}

pub(crate) fn load(name: &str) -> Result<SmartRule, LoadError> {
    load_in(&playlists::data_dir(), name)
}

// The rule of a smart playlist to carry out, none when its file can't be
// read or its rule can't be carried out, see `SmartRule::query()`
pub(crate) fn load_query(name: &str) -> Option<Query> {
    load(name).ok()?.query().ok()
}

fn load_in(dir: &Path, name: &str) -> Result<SmartRule, LoadError> {
    let path = path_in(dir, name).ok_or(LoadError::Missing)?;
    let contents = match utils::read_up_to(&path, MAX_FILE_SIZE as u64) {
        Ok(Some(contents)) => contents,
        Ok(None) => {
            warn!("The smart playlist {path:?} is larger than {MAX_FILE_SIZE} bytes");
            return Err(LoadError::Unreadable);
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(LoadError::Missing),
        Err(e) => {
            warn!("Unable to read the smart playlist {path:?}: {e}");
            return Err(LoadError::Unreadable);
        }
    };
    from_file_text(&contents).inspect_err(|e| match e {
        LoadError::Missing | LoadError::Unreadable => {
            warn!("The smart playlist {path:?} has no rule that can be read");
        }
        LoadError::Newer => warn!("The smart playlist {path:?} is in a newer syntax"),
    })
}

// The syntax is looked at first, as the rest of a newer file can be
// anything
fn from_file_text(contents: &[u8]) -> Result<SmartRule, LoadError> {
    let mut keys: Map<String, Value> =
        serde_json::from_slice(contents).map_err(|_| LoadError::Unreadable)?;
    match keys.remove("syntax").as_ref().and_then(Value::as_u64) {
        Some(syntax) if syntax == u64::from(SYNTAX_VERSION) => (),
        Some(syntax) if syntax > u64::from(SYNTAX_VERSION) => return Err(LoadError::Newer),
        _ => return Err(LoadError::Unreadable),
    }
    let Some(Value::String(text)) = keys.remove("rule") else {
        return Err(LoadError::Unreadable);
    };
    let description = match keys.remove("description") {
        Some(Value::String(description)) => description_of(&description),
        // Another kind of value is left out, or it would be written again
        // beside the description typed in the editor
        _ => None,
    };
    let endless = keys.remove("endless").and_then(|value| value.as_bool()) == Some(true);
    Ok(SmartRule {
        text,
        description,
        endless,
        others: keys,
    })
}

// Writes the file of a new smart playlist, whose name has been checked
// with `playlists::check_name()`. A smart playlist that took the name
// since is kept, and the new one isn't made, which fails as `AlreadyExists`
pub(crate) fn create(name: &str, rule: &SmartRule) -> std::io::Result<()> {
    create_in(&playlists::data_dir(), name, rule)
}

fn create_in(dir: &Path, name: &str, rule: &SmartRule) -> std::io::Result<()> {
    let (path, text) = file_in(dir, name, rule)?;
    playlists::write_new_bytes(&path, text.as_bytes())
}

// Writes a smart playlist's file again, over the one it had
pub(crate) fn save(name: &str, rule: &SmartRule) -> std::io::Result<()> {
    save_in(&playlists::data_dir(), name, rule)
}

fn save_in(dir: &Path, name: &str, rule: &SmartRule) -> std::io::Result<()> {
    let (path, text) = file_in(dir, name, rule)?;
    playlists::write_bytes(&path, text.as_bytes()).map_err(std::io::Error::other)
}

// A smart playlist's file, and the text to write to it
fn file_in(dir: &Path, name: &str, rule: &SmartRule) -> std::io::Result<(PathBuf, String)> {
    let path = path_in(dir, name).ok_or_else(|| playlists::invalid_name(name))?;
    let text = file_text(rule)?;
    // Kept from a file edited by hand, the other keys could make a file
    // that isn't read again, which would lose the rule
    if text.len() > MAX_FILE_SIZE {
        return Err(std::io::Error::other(format!(
            "The smart playlist {name:?} would be larger than {MAX_FILE_SIZE} bytes"
        )));
    }
    Ok((path, text))
}

// The keys Dismas writes come first, and the others after them
#[derive(Serialize)]
struct FileKeys<'a> {
    syntax: u32,
    rule: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    endless: bool,
    #[serde(flatten)]
    others: &'a Map<String, Value>,
}

fn file_text(rule: &SmartRule) -> std::io::Result<String> {
    let keys = FileKeys {
        syntax: SYNTAX_VERSION,
        rule: &rule.text,
        description: rule.description(),
        endless: rule.endless,
        others: &rule.others,
    };
    let mut text = serde_json::to_string_pretty(&keys)?;
    text.push('\n');
    Ok(text)
}

// Renames a smart playlist's file; the new name has been checked with
// `playlists::check_name()`
pub(crate) fn rename(name: &str, new_name: &str) -> std::io::Result<()> {
    rename_in(&playlists::data_dir(), name, new_name)
}

pub(crate) fn rename_in(dir: &Path, name: &str, new_name: &str) -> std::io::Result<()> {
    let path = |name: &str| path_in(dir, name).ok_or_else(|| playlists::invalid_name(name));
    utils::rename_without_replacing(&path(name)?, &path(new_name)?)
}

// Moves a smart playlist's file to the trash, from where it can be restored
pub(crate) fn trash(name: &str) -> Result<(), glib::Error> {
    trash_in(&playlists::data_dir(), name)
}

pub(crate) fn trash_in(dir: &Path, name: &str) -> Result<(), glib::Error> {
    let path = path_in(dir, name).ok_or_else(|| playlists::invalid_name_error(name))?;
    gio::File::for_path(path).trash(gio::Cancellable::NONE)
}

fn path_in(dir: &Path, name: &str) -> Option<PathBuf> {
    playlists::file_in(dir, name, Kind::SmartPlaylist)
}

#[cfg(test)]
mod tests;
