// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// The copies of playlists kept up to date in the export folder, see
// `crate::kept_copies`: which playlists have one, when they're written,
// and what the user is told. A playlist is written a few seconds after it
// last changed, as a drag or a removal saves it at once, and when the
// window closes or the app quits. A smart playlist made by the user is
// written with the tracks its rule picks, after each scan that changed the
// library, the first one too, after its rule is saved, and every few
// minutes while the play stats change, for a rule that reads them, see
// `write_smart_copies()`; and only once a drive that has tracks is back,
// see `send_smart_write()`. Not one whose rule picks at random, which would
// be another list at each write, and which a sync tool would send again

use std::{
    cell::{Cell, OnceCell, RefCell},
    collections::{BTreeSet, HashMap, HashSet},
    time::Duration,
};

use adw::prelude::*;

use super::*;
use crate::{
    kept_copies::{self as copies, CopyConfig, Job, Outcome, Report, Writer},
    playlists::{KeptRename, Kind},
    search_query::Query,
};

// How long after a playlist's last change its copy is written
const SETTLE_TIME: Duration = Duration::from_secs(3);

// How long after startup the copies of playlists that changed since they
// were written are written, out of the way of the startup's own reads
const STARTUP_DELAY: Duration = Duration::from_secs(10);

// How often the copies of the smart playlists whose rules read the play
// stats are written again, if the stats changed since
const STATS_INTERVAL: Duration = Duration::from_secs(5 * 60);

#[derive(Debug, Default)]
pub(crate) struct KeptCopies {
    writer: OnceCell<Writer>,
    // The playlists that changed since their copies were last written
    dirty: RefCell<BTreeSet<String>>,
    timer: RefCell<Option<glib::SourceId>>,
    // The playlists whose copies the user was told were changed by another
    // program, once until Dismas writes them again, as each write of a
    // playlist that changed would tell it again; and whether the folder
    // wasn't there, once a session
    told_changed: RefCell<HashSet<String>>,
    told_missing: Cell<bool>,
    // The play stats' `writes()` when the copies of the smart playlists
    // whose rules read them were last written
    stats_written: Cell<u64>,
    // The last write asked for each smart playlist, by a number that goes
    // up, so that the tracks its rule picked earlier, if they come later,
    // aren't written over them, see `send_write()`
    smart_writes: RefCell<HashMap<String, u64>>,
    next_smart_write: Cell<u64>,
    // Whether the smart playlists' copies wait to be written once the
    // library is whole, see `library_whole()`
    smart_pending: Cell<bool>,
    // Whether the last scan read the music folders without failing
    scan_whole: Cell<bool>,
    // The copies whose records are to go once the writer starts, see
    // `Window::forget_copies()`
    forgotten: RefCell<Vec<String>>,
}

impl KeptCopies {
    // A scan ended, which read the music folders `whole`, or failed partway,
    // and after which the copies of the smart playlists are written, if
    // it `changed` the library, once it settles, see
    // `Window::library_settled()`
    pub(super) fn scan_ended(&self, whole: bool, changed: bool) {
        self.scan_whole.set(whole);
        if changed {
            self.smart_pending.set(true);
        }
    }

    // Whether the library is whole, see `Window::library_whole()`, while a
    // scan or the renames are `settling` it, or not
    fn library_whole(&self, settling: bool) -> bool {
        self.scan_whole.get() && !settling
    }

    // Whether the copies of the smart playlists are written now: they were
    // `asked` to be, now or before, and the library is whole
    fn smart_due(&self, asked: bool, settling: bool) -> bool {
        if asked {
            self.smart_pending.set(true);
        }
        if !self.smart_pending.get() || !self.library_whole(settling) {
            return false;
        }
        self.smart_pending.set(false);
        true
    }
}

impl Window {
    pub(super) fn setup_kept_copies(&self) {
        let (writer, reports) = Writer::start();
        let _ = self.imp().kept_copies.writer.set(writer);
        // Those of the playlists deleted outside the app, see
        // `setup_playlists()`
        self.forget_copies(self.imp().kept_copies.forgotten.take());
        let win = self.downgrade();
        glib::spawn_future_local(async move {
            while let Ok(report) = reports.recv().await {
                let Some(win) = win.upgrade() else {
                    break;
                };
                win.copy_written(report);
            }
        });

        let settings = &self.imp().settings;
        // The copies follow the folder, the music folders, which decide the
        // tracks written relative to the copy and the paths they're given
        // elsewhere, and the way paths are written
        for key in [
            "export-folder",
            "music-folders",
            "export-absolute-paths",
            "export-path-mappings",
        ] {
            settings.connect_changed(
                Some(key),
                clone!(
                    #[weak(rename_to = win)]
                    self,
                    move |_, _| win.write_all_copies()
                ),
            );
        }
        settings.connect_changed(
            Some("kept-playlists"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |settings, _| {
                    win.imp()
                        .playlists_page
                        .set_kept_playlists(&copies::kept_playlists(settings));
                }
            ),
        );
        settings.connect_changed(
            Some("kept-smart-playlists"),
            clone!(
                #[weak(rename_to = win)]
                self,
                move |settings, _| {
                    win.imp()
                        .playlists_page
                        .set_kept_smart_playlists(&copies::kept_smart_playlists(settings));
                }
            ),
        );
        glib::timeout_add_local(
            STATS_INTERVAL,
            clone!(
                #[weak(rename_to = win)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    // Counted as written only once the copies are, as a scan
                    // that changes nothing doesn't write them, see
                    // `write_smart_copies()`; until then, the next tick tries
                    let writes = play_stats::writes();
                    let kept = &win.imp().kept_copies;
                    if kept.stats_written.get() != writes && win.write_stats_copies() {
                        kept.stats_written.set(writes);
                    }
                    glib::ControlFlow::Continue
                }
            ),
        );
        glib::timeout_add_local_once(
            STARTUP_DELAY,
            clone!(
                #[weak(rename_to = win)]
                self,
                move || win.write_changed_copies()
            ),
        );
    }

    // Whether there was an export folder to send it with
    fn send_copy_job(&self, job: impl FnOnce(CopyConfig) -> Job) -> bool {
        let Some(config) = CopyConfig::from_settings(&self.imp().settings) else {
            return false;
        };
        if let Some(writer) = self.imp().kept_copies.writer.get() {
            writer.send(job(config));
        }
        true
    }

    fn is_kept(&self, name: &str) -> bool {
        copies::is_kept(&self.imp().settings, name)
    }

    fn is_kept_smart(&self, name: &str) -> bool {
        copies::is_kept_smart(&self.imp().settings, name)
    }

    // Writes the copies of the smart playlists kept, with the tracks their
    // rules pick now, once the library is whole, see `library_whole()`, if
    // they were `asked` to be now or before. After a scan that changed the
    // library, and after the first one, which reads what changed while
    // Dismas was closed, as the library is whole then, see
    // `KeptCopies::scan_ended()`, once the renames are followed, see
    // `library_settled()`
    pub(super) fn write_smart_copies(&self, asked: bool) {
        // A scan that changed the library can end with another one starting
        // at once, as files changed while it read them, and the write waits
        // for its end
        if !self
            .imp()
            .kept_copies
            .smart_due(asked, self.library_settling())
        {
            return;
        }
        for name in copies::kept_smart_playlists(&self.imp().settings) {
            if let Some(query) = kept_rule(&name) {
                self.send_smart_write(&name, query, false, false);
            }
        }
    }

    // Writes the copies of the smart playlists kept whose rules read the
    // play stats, as they change; whether the library was whole, see
    // `library_whole()`, so that they were
    fn write_stats_copies(&self) -> bool {
        if !self.library_whole() {
            return false;
        }
        for name in copies::kept_smart_playlists(&self.imp().settings) {
            let Some(query) = kept_rule(&name) else {
                continue;
            };
            let needs = query.rule_needs();
            if needs.any_plays() || needs.any_favorites() {
                self.send_smart_write(&name, query, false, false);
            }
        }
        true
    }

    // Whether the library is read whole: not before the first scan is over,
    // nor in the middle of one, as when it's read again for a new version of
    // its schema; a smart playlist's copy written from it then would be
    // sent half, until the scan's end writes it again. Nor after a scan
    // that failed partway, which keeps the tracks it wrote before it
    // failed, and after a new version of the schema has none of the others;
    // the copies wait for a scan that doesn't fail. Nor while the renames
    // are followed, as a renamed file's play stats and favorites are still
    // at its old path: a rule that reads them would leave it out
    fn library_whole(&self) -> bool {
        self.imp()
            .kept_copies
            .library_whole(self.library_settling())
    }

    // A smart playlist's rule was saved: its copy is written again with
    // the tracks it picks now, unless it picks at random now, which ends
    // keeping it, as its menu no longer has the item to end it with
    pub(super) fn kept_smart_playlist_changed(&self, name: &str) {
        if !self.is_kept_smart(name) {
            return;
        }
        // First, as it doesn't read the library
        if rule_files::load(name).is_ok_and(|rule| rule.picks_at_random()) {
            self.let_go_of_copy(name, Kind::SmartPlaylist);
            self.add_toast(i18n_k(
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a smart playlist
                "The copy of “{playlist}” is no longer kept up to date, as its rule picks at random",
                &[("playlist", name)],
            ));
            return;
        }
        // Written with the others once the library is whole
        if !self.library_whole() {
            self.write_smart_copies(true);
            return;
        }
        self.send_write(name, false, false);
    }

    // A playlist's file was written: its copy is, once it stops changing
    pub(super) fn playlist_saved(&self, name: &str) {
        if !self.is_kept(name) {
            return;
        }
        let kept = &self.imp().kept_copies;
        kept.dirty.borrow_mut().insert(name.to_string());
        if let Some(source) = kept.timer.take() {
            source.remove();
        }
        let source = glib::timeout_add_local_once(
            SETTLE_TIME,
            clone!(
                #[weak(rename_to = win)]
                self,
                move || {
                    // It ran, so it's gone
                    win.imp().kept_copies.timer.take();
                    win.write_dirty_copies();
                }
            ),
        );
        kept.timer.replace(Some(source));
    }

    fn write_dirty_copies(&self) {
        let names = self.imp().kept_copies.dirty.take();
        for name in names {
            self.send_write(&name, false, false);
        }
    }

    // `force` writes over a copy that another program changed; `first`
    // says that keeping the copy was just turned on, to say so once it's
    // written. A smart playlist's rule is carried out first, in a worker.
    // A playlist kept whose file is there is written as one, even if its
    // name is also among the smart playlists kept: a smart playlist deleted
    // outside the app leaves its name there until the next start, see
    // `PlaylistStore::retain_smart()`, and its copy would never be written
    fn send_write(&self, name: &str, force: bool, first: bool) {
        if !self.is_kept_smart(name)
            || copies::is_kept_playlist(&self.imp().settings, name) && playlists::exists(name)
        {
            self.send_copy_job(|config| Job::Write {
                name: name.to_string(),
                config,
                force,
                first,
            });
            return;
        }
        if let Some(query) = kept_rule(name) {
            self.send_smart_write(name, query, force, first);
        }
    }

    // Writes the copy of a kept smart playlist with the tracks that its
    // `query` picks now, carried out in a worker. Not while a music folder
    // that has tracks is away, as a drive that isn't plugged in: its tracks
    // would be left out, as they can't play, and a sync tool would delete
    // them from the phone. The copy waits for the end of a scan then, see
    // `write_smart_copies()`, as one starts when a drive is plugged in,
    // unless the user asked for it now, `force` or `first`. The folders are
    // looked at as the rule is carried out, rather than taken from the last
    // reload of the albums, which a drive just plugged in can be ahead of
    fn send_smart_write(&self, name: &str, query: Query, force: bool, first: bool) {
        let name = name.to_string();
        let imp = self.imp();
        let kept = &imp.kept_copies;
        let number = kept.next_smart_write.get() + 1;
        kept.next_smart_write.set(number);
        kept.smart_writes.borrow_mut().insert(name.clone(), number);
        let sources = library::SearchSources::of_folders(&imp.settings);
        let folders = library::music_folders(&imp.settings);
        let waits_for_folders = !force && !first;
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let picked = gio::spawn_blocking(move || {
                    let roots = library::roots(&folders);
                    if waits_for_folders && library::has_tracks_in(&roots.unavailable) {
                        return Err(());
                    }
                    Ok(library::rule_tracks(
                        &query,
                        Some(&sources),
                        &roots.hidden(),
                        None,
                    ))
                })
                .await
                .unwrap_or(Ok(None));
                let tracks = match picked {
                    Ok(Some(tracks)) => tracks,
                    Ok(None) => return,
                    Err(()) => {
                        debug!("The copy of “{name}” waits for the music folders that are away");
                        win.imp().kept_copies.smart_pending.set(true);
                        return;
                    }
                };
                // Renamed, deleted or no longer kept meanwhile, or written
                // again since, after the rename's or the removal's job
                let latest =
                    win.imp().kept_copies.smart_writes.borrow().get(&name) == Some(&number);
                if !win.is_kept_smart(&name) || !latest {
                    return;
                }
                let files = files_of(tracks.paths);
                win.send_copy_job(|config| Job::WriteTracks {
                    name,
                    files,
                    config,
                    force,
                    first,
                });
            }
        ));
    }

    // Turns keeping the copy of a playlist of a kind off, as the user
    // asked: the copy stays as it is, and is the user's from then on, see
    // `Job::Forget`, unless a playlist of the other kind still keeps it,
    // see `PlaylistStore::stop_keeping()`
    fn let_go_of_copy(&self, name: &str, kind: Kind) {
        self.playlists().stop_keeping(name, kind);
        if !self.is_kept(name) {
            self.imp().kept_copies.dirty.borrow_mut().remove(name);
            self.forget_copies(vec![name.to_string()]);
        }
    }

    // The copies of playlists no longer kept stay as they are, and are the
    // user's from then on, see `Job::Forget`: as when keeping one is turned
    // off, or for those a playlist deleted outside the app left, see
    // `PlaylistStore::drop_kept_left()`. Before the writer starts, they
    // wait for it
    pub(super) fn forget_copies(&self, names: Vec<String>) {
        self.forget_copies_of(names, CopyConfig::from_settings(&self.imp().settings));
    }

    // The same, with the export folder whose copies that were to go are
    // removed meanwhile, see `Job::Forget`
    fn forget_copies_of(&self, names: Vec<String>, config: Option<CopyConfig>) {
        if names.is_empty() {
            return;
        }
        let kept = &self.imp().kept_copies;
        {
            let mut dirty = kept.dirty.borrow_mut();
            for name in &names {
                dirty.remove(name);
            }
        }
        match kept.writer.get() {
            Some(writer) => writer.send(Job::Forget { names, config }),
            None => kept.forgotten.borrow_mut().extend(names),
        }
    }

    // Stop Keeping Copies, in Preferences: no copy is kept from then on,
    // and those of the playlists and the smart playlists that were are the
    // user's, as when keeping one is turned off. Gives whether some were
    pub(crate) fn let_go_of_all_copies(&self) -> bool {
        // Of the export folder, which goes with them
        let config = CopyConfig::from_settings(&self.imp().settings);
        let names = self.playlists().stop_keeping_all();
        self.imp().kept_copies.dirty.borrow_mut().clear();
        if names.is_empty() {
            return false;
        }
        self.forget_copies_of(names, config);
        true
    }

    // Turns keeping the copy of a name off, of either kind, see
    // `PlaylistStore::stop_keeping_copy()`; the copy stays as it is, and so
    // does its record
    fn stop_keeping_copy(&self, name: &str) {
        self.playlists().stop_keeping_copy(name);
        self.imp().kept_copies.dirty.borrow_mut().remove(name);
    }

    fn write_all_copies(&self) {
        let names = copies::kept_playlists(&self.imp().settings);
        self.imp().kept_copies.dirty.borrow_mut().extend(names);
        self.write_dirty_copies();
        self.write_smart_copies(true);
    }

    // At startup, only the copies that are behind their playlists, so that
    // a folder on a drive that isn't plugged in isn't looked for, and those
    // of playlists deleted while it couldn't be reached, which the thread
    // knows of. That's sent even when no playlist is kept
    fn write_changed_copies(&self) {
        let names: Vec<String> = copies::kept_playlists(&self.imp().settings)
            .into_iter()
            .filter(|name| playlists::exists(name))
            .collect();
        self.send_copy_job(|config| Job::Startup { names, config });
    }

    // Writes what changed, and waits for it, for a while at most, as the
    // window closes or the app quits
    pub(crate) fn flush_kept_copies(&self) {
        let kept = &self.imp().kept_copies;
        if let Some(source) = kept.timer.take() {
            source.remove();
        }
        self.write_dirty_copies();
        if let Some(writer) = kept.writer.get() {
            writer.flush();
        }
    }

    // A playlist or a smart playlist was renamed, and the store renamed
    // its kept copy's record, as `kept` says, see
    // `PlaylistStore::rename_kept()`
    pub(super) fn kept_copy_renamed(&self, name: &str, new_name: &str, kept: KeptRename) {
        match kept {
            KeptRename::NotKept => return,
            // The copy can't follow the playlist, so it goes, as with any
            // rename the old name does, rather than stay behind, never
            // written again; the user is told once the thread says whether
            // it went
            KeptRename::Collided { other } => {
                self.imp().kept_copies.dirty.borrow_mut().remove(name);
                let sent = self.send_copy_job(|config| Job::Remove {
                    name: name.to_string(),
                    config,
                    collided: Some(other.clone()),
                });
                if !sent {
                    self.tell_collided(name, &other, false);
                }
                return;
            }
            KeptRename::Renamed => {}
        }
        self.imp().kept_copies.dirty.borrow_mut().remove(name);
        self.send_copy_job(|config| Job::Rename {
            name: name.to_string(),
            new_name: new_name.to_string(),
            config,
        });
        // A smart playlist's copy is written from the library once it's
        // whole, as after its rule is saved: in the middle of a scan, a sync
        // tool would delete the tracks not read yet from the phone
        if self.is_kept_smart(new_name) && !self.library_whole() {
            self.write_smart_copies(true);
        } else {
            self.send_write(new_name, false, false);
        }
    }

    // A playlist or a smart playlist whose copy was kept was deleted, and
    // the store no longer keeps it: the copy goes too
    pub(super) fn kept_copy_deleted(&self, name: &str) {
        self.imp().kept_copies.dirty.borrow_mut().remove(name);
        self.send_copy_job(|config| Job::Remove {
            name: name.to_string(),
            config,
            collided: None,
        });
    }

    // A renamed playlist's copy would have had the name of the copy of
    // `other`. `name` is the old name, which the copy has
    fn tell_collided(&self, name: &str, other: &str, removed: bool) {
        let names = [("playlist", name), ("other", other)];
        self.add_toast(if removed {
            i18n_k(
                // Translators: `{playlist}` and `{other}` must be left
                // unmodified; they are expanded to the old name of a
                // playlist that was renamed, and to the name of another
                // playlist
                "The copy of “{playlist}” was removed from the export folder, as under its new name it would replace the copy of “{other}”",
                &names,
            )
        } else {
            i18n_k(
                // Translators: `{playlist}` and `{other}` must be left
                // unmodified; they are expanded to the old name of a
                // playlist that was renamed, and to the name of another
                // playlist
                "The copy of “{playlist}” is no longer kept up to date, as under its new name it would replace the copy of “{other}”",
                &names,
            )
        });
    }

    // The check item of the menu of a playlist, or of a smart playlist
    // made by the user, `smart`. Without an export folder, one is asked for
    // first. A name whose copy another playlist keeps, of the other kind
    // too, as one restored from the trash, isn't kept, as both would write
    // the copy
    pub(super) async fn set_keep_copy(&self, name: &str, smart: bool, keep: bool) {
        let kind = if smart {
            Kind::SmartPlaylist
        } else {
            Kind::Playlist
        };
        if name.is_empty() || !self.playlists().has(name, kind) {
            return;
        }
        let settings = &self.imp().settings;
        if !keep {
            self.let_go_of_copy(name, kind);
            return;
        }
        if let Some(other) = self.playlists().colliding_copy(name, kind, name) {
            self.add_toast(i18n_k(
                // Translators: `{playlist}` must be left unmodified; it is
                // expanded to the name of a playlist
                "The copy of “{playlist}” would have the same name in the export folder",
                &[("playlist", &other)],
            ));
            return;
        }
        if copies::export_folder(settings).is_none() {
            match copies::choose_export_folder(Some(self.upcast_ref()), settings).await {
                Ok(true) => (),
                Ok(false) => return,
                Err(message) => {
                    self.add_toast(message);
                    return;
                }
            }
        }
        self.playlists().keep_copy(name, smart);
        self.send_write(name, false, true);
    }

    fn copy_written(&self, report: Report) {
        let Report {
            name,
            outcome,
            asked,
            first,
        } = report;
        // A playlist that's kept no longer, by then
        let outcome = match outcome {
            Outcome::Collided { other, removed } => {
                self.tell_collided(&name, &other, removed);
                return;
            }
            outcome => outcome,
        };
        // Turned off or deleted meanwhile
        if !self.is_kept(&name) {
            return;
        }
        let kept = &self.imp().kept_copies;
        if outcome == Outcome::Written {
            kept.told_changed.borrow_mut().remove(&name);
        }
        match outcome {
            Outcome::Written if first => {
                let folder = copies::export_folder(&self.imp().settings)
                    .map_or_default(|folder| utils::home_path(folder.shown_path()));
                self.add_toast(i18n_k(
                    // Translators: `{playlist}` and `{folder}` must be left
                    // unmodified; they are expanded to the name of a
                    // playlist and to the path of a folder
                    "A copy of “{playlist}” is kept in “{folder}”",
                    &[("playlist", &name), ("folder", &folder)],
                ));
            }
            Outcome::Written => (),
            Outcome::Conflict if first => self.ask_to_replace_copy(&name),
            Outcome::Conflict => {
                if !kept.told_changed.borrow_mut().insert(name.clone()) {
                    return;
                }
                self.add_toast_with_button(
                    i18n_k(
                        // Translators: `{playlist}` must be left unmodified;
                        // it is expanded to the name of a playlist
                        "The copy of “{playlist}” was changed by another program, so it's no longer updated",
                        &[("playlist", &name)],
                    ),
                    i18n("_Replace"),
                    move |win| win.send_write(&name, true, false),
                );
            }
            Outcome::FolderMissing => {
                if asked && !kept.told_missing.replace(true) {
                    self.add_toast(i18n(
                        "The export folder can't be reached, so the copies of playlists aren't kept up to date",
                    ));
                }
            }
            // Told above
            Outcome::Collided { .. } => (),
            Outcome::Failed => {
                if asked {
                    self.add_toast(i18n_k(
                        // Translators: `{playlist}` must be left unmodified;
                        // it is expanded to the name of a playlist
                        "Unable to write the copy of “{playlist}”",
                        &[("playlist", &name)],
                    ));
                }
            }
        }
    }

    // When keeping a copy was turned on, and a file of its name that Dismas
    // didn't write is in the folder
    fn ask_to_replace_copy(&self, name: &str) {
        let dialog = adw::AlertDialog::builder()
            // Translators: `{file}` must be left unmodified; it is expanded
            // to the name of a file
            .heading(i18n_k(
                "Replace “{file}”?",
                &[("file", &copies::copy_file_name(name))],
            ))
            .body(i18n(
                "A file of this name is already in the export folder, and Dismas didn't write it.",
            ))
            .close_response("cancel")
            .default_response("cancel")
            .build();
        dialog.add_responses(&[("cancel", &i18n("_Cancel")), ("replace", &i18n("_Replace"))]);
        dialog.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
        let name = name.to_string();
        dialog.connect_response(
            None,
            clone!(
                #[weak(rename_to = win)]
                self,
                move |_, response| {
                    if response == "replace" {
                        win.send_write(&name, true, true);
                    } else {
                        win.stop_keeping_copy(&name);
                    }
                }
            ),
        );
        dialog.present(Some(self));
    }
}

// The rule of a kept smart playlist to carry out for its copy: none for one
// that picks at random, whose copy isn't kept, see
// `Window::kept_smart_playlist_changed()`
fn kept_rule(name: &str) -> Option<Query> {
    rule_files::load(name)
        .ok()
        .filter(|rule| !rule.picks_at_random())?
        .query()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The copies of the smart playlists asked for are written from a
    // library that's whole: not before the first scan, nor after one that
    // failed partway, nor while the renames it found are followed, after
    // which what waited is written, once
    #[test]
    fn the_smart_copies_wait_for_a_whole_settled_library() {
        let kept = KeptCopies::default();
        assert!(!kept.smart_due(true, false));
        kept.scan_ended(false, true);
        assert!(!kept.smart_due(false, false));
        // The renames are followed after the scan's end
        kept.scan_ended(true, true);
        assert!(!kept.smart_due(false, true));
        assert!(kept.smart_due(false, false));
        assert!(!kept.smart_due(false, false));
        // A scan that changed nothing asks for nothing
        kept.scan_ended(true, false);
        assert!(!kept.smart_due(false, false));
        // A later scan that failed keeps them waiting for the next one
        kept.scan_ended(false, true);
        assert!(!kept.smart_due(false, false));
        kept.scan_ended(true, false);
        assert!(kept.smart_due(false, false));
    }
}
