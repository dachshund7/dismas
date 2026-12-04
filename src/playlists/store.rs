// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// What's kept of each playlist, by its name, empty for the queue: its file,
// its order from before a shuffle, the marks of the queue's tracks that its
// smart playlists put in, where playback was in it, the smart playlist it
// follows, whether its copy is kept, and whether it's the selected one.
// The store is the only code that changes them, so that an operation on a
// playlist, as a rename, changes every one of them, in an order that a
// crash in between can't make lose anything. It keeps nothing itself: the
// files and the settings are read on each call, so that a playlist deleted
// outside the app is noticed. The window acts on what each operation
// reports, for the rows, the toasts and the copies of the playlists

use super::*;
use crate::{
    kept_copies,
    resume_point::{ResumePoint, ResumePoints},
    rule_files::SmartRule,
};

#[derive(Clone, Debug)]
pub(crate) struct PlaylistStore {
    // The data dir, `data_dir()`, or a test's own folder
    dir: PathBuf,
    settings: gio::Settings,
}

impl PlaylistStore {
    pub(crate) fn new(dir: PathBuf, settings: gio::Settings) -> Self {
        Self { dir, settings }
    }

    // The name of the selected playlist, empty for the queue
    pub(crate) fn selected(&self) -> String {
        self.settings.string("selected-playlist").into()
    }

    // Selects a playlist, which only changes which one the queue's tracks
    // are saved to; the key can be locked down by the system administrator
    pub(crate) fn select(&self, name: &str) {
        if let Err(e) = self.settings.set_string("selected-playlist", name) {
            warn!("Unable to store the selected playlist: {e}");
        }
    }

    // Saves the tracks of the queue to the selected playlist, `name`; for
    // the queue, which of them its smart playlists put in, `picks`, goes
    // first, so that a crash in between can't leave tracks it added
    // unmarked for good, as they don't come in again. Without `picks`, the
    // marks are left as they are. A saved playlist that's gone, as one
    // deleted while the queue loads in its place, isn't written again.
    // Gives whether the playlist was saved, or tried to be
    pub(crate) fn save_queue(
        &self,
        name: &str,
        files: &[gio::File],
        picks: Option<&[Pick]>,
    ) -> bool {
        if self.is_gone(name) {
            return false;
        }
        if name.is_empty() {
            if let Some(picks) = picks {
                save_picked_in(&self.dir, picks);
            }
        } else {
            debug_assert!(picks.is_none(), "only the queue's tracks are marked");
        }
        save_in(&self.dir, name, files);
        true
    }

    // Makes a saved playlist of the tracks; the name has been checked with
    // `check_name()`. A playlist that took the name since is kept, and the
    // new one isn't made, which fails as `AlreadyExists`. What a playlist of
    // that name left, as one deleted outside the app, goes: its order from
    // before a shuffle, where playback was in it, what it followed, which
    // the rows of the playlists say, and whether its copy was kept, see
    // `drop_kept_left()`
    pub(crate) fn create(&self, name: &str, files: &[gio::File]) -> std::io::Result<Created> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid_name(name));
        }
        create_in(&self.dir, name, files)?;
        ResumePoints::update(&self.settings, |points| points.remove(name));
        let following = self.end_following(name).is_some();
        let smart_gone = !self.has(name, Kind::SmartPlaylist);
        Ok(Created {
            following,
            left_copies: self.drop_kept_left(name, true, smart_gone),
        })
    }

    // Makes a smart playlist's file, as `create()` does a playlist's, of
    // which only whether its copy was kept was left, see `drop_kept_left()`
    pub(crate) fn create_smart(
        &self,
        name: &str,
        rule: &SmartRule,
    ) -> std::io::Result<Vec<String>> {
        crate::rule_files::create_in(&self.dir, name, rule)?;
        let playlist_gone = !self.has(name, Kind::Playlist);
        Ok(self.drop_kept_left(name, playlist_gone, true))
    }

    // Makes a saved playlist of the queue's tracks, `files`, which goes on
    // as the queue would: shuffled like it, to put back the same order,
    // from where it is once it's played, and following what it follows, if
    // anything, see `Following::copied()`. The queue's point is saved first.
    // Gives the names whose copies a playlist of its name left, see `create()`
    pub(crate) fn save_queue_as(
        &self,
        name: &str,
        files: &[gio::File],
    ) -> std::io::Result<Vec<String>> {
        let name = name.trim();
        let created = self.create(name, files)?;
        copy_unshuffled_in(&self.dir, "", name);
        ResumePoints::update(&self.settings, |points| points.copy("", name));
        if let Some(copied) = self.following("").as_ref().and_then(Following::copied) {
            self.set_following(name, Some(&copied));
        }
        Ok(created.left_copies)
    }

    // Renames a saved playlist, with what's kept of it: its file first,
    // and its order from before a shuffle, then where playback was in it,
    // what it follows, whether its copy is kept, see `rename_kept()`, and
    // whether it's selected; the new name has been checked with
    // `check_name()`. A playlist that took the new name since is kept, and
    // nothing changes, which fails as `AlreadyExists`. What a playlist of
    // the new name left, as one deleted outside the app, goes, as with
    // `create()`, and the kept copy a smart playlist of the old name left
    pub(crate) fn rename(&self, name: &str, new_name: &str) -> std::io::Result<Renamed> {
        let new_name = new_name.trim();
        if name.is_empty() || new_name.is_empty() {
            return Err(invalid_name(if name.is_empty() { name } else { new_name }));
        }
        rename_in(&self.dir, name, new_name)?;
        let mut left_copies =
            self.drop_kept_left(new_name, true, !self.has(new_name, Kind::SmartPlaylist));
        left_copies.extend(self.drop_kept_left(name, false, !self.has(name, Kind::SmartPlaylist)));
        ResumePoints::update(&self.settings, |points| points.rename(name, new_name));
        self.update_followings(|followings| followings.rename(name, new_name));
        let kept = self.rename_kept(name, new_name, Kind::Playlist);
        let selected = self.selected() == name;
        if selected {
            self.select(new_name);
        }
        Ok(Renamed {
            selected,
            kept,
            left_copies,
        })
    }

    // Deletes a saved playlist: its file goes to the trash, with its order
    // from before a shuffle, then what else is kept of it, see `forget()`.
    // One that can't be trashed keeps all it had
    pub(crate) fn delete(&self, name: &str) -> Result<Deleted, glib::Error> {
        if name.is_empty() {
            return Err(invalid_name_error(name));
        }
        trash_in(&self.dir, name)?;
        Ok(self.forget(name))
    }

    // What's kept of a saved playlist whose file went: its order from
    // before a shuffle, where playback was in it, what it followed, and
    // whether its copy is kept. Gives whether it was selected, which the
    // window switches away from, and kept, whose copy goes
    fn forget(&self, name: &str) -> Deleted {
        if name.is_empty() {
            return Deleted::default();
        }
        drop_unshuffled_in(&self.dir, name);
        ResumePoints::update(&self.settings, |points| points.remove(name));
        let following = self.end_following(name);
        let kept = self.stop_keeping(name, Kind::Playlist);
        Deleted {
            selected: self.selected() == name,
            kept,
            following,
        }
    }

    // Deletes a smart playlist: its file goes to the trash, then whether
    // its copy is kept, see `stop_keeping()`, which it gives. What follows
    // it is left to the window, which also checks what follows the rules
    // that changed
    pub(crate) fn delete_smart(&self, name: &str) -> Result<bool, glib::Error> {
        crate::rule_files::trash_in(&self.dir, name)?;
        Ok(self.stop_keeping(name, Kind::SmartPlaylist))
    }

    // Stops keeping the copy of a playlist of a kind, which stays as it
    // is, and the other kind's of its name if no file of that kind has it,
    // as one deleted outside the app left, see `drop_kept_left()`. Gives
    // whether the copy was kept and no longer is: both kinds share the
    // names of their copies, and a playlist of the other kind can still
    // keep the name, as when it was restored from the trash, whose copy it
    // is then
    pub(crate) fn stop_keeping(&self, name: &str, kind: Kind) -> bool {
        let playlists = kind == Kind::Playlist || !self.has(name, Kind::Playlist);
        let smart = kind == Kind::SmartPlaylist || !self.has(name, Kind::SmartPlaylist);
        self.drop_kept(name, playlists, smart) && !kept_copies::is_kept(&self.settings, name)
    }

    // Stops keeping the copy of a name, whichever kind kept it, as when the
    // user won't have it replace a file Dismas didn't write: a playlist of
    // each kind that kept it would both write it
    pub(crate) fn stop_keeping_copy(&self, name: &str) {
        self.drop_kept(name, true, true);
    }

    // Drops the name from the kept copies of the playlists, `playlists`,
    // and of the smart playlists, `smart`. Gives whether either kept it
    fn drop_kept(&self, name: &str, playlists: bool, smart: bool) -> bool {
        let mut dropped = false;
        let mut drop = |kept: &mut Vec<String>| {
            let before = kept.len();
            kept.retain(|kept| kept != name);
            dropped |= kept.len() != before;
        };
        if playlists {
            kept_copies::update_kept_playlists(&self.settings, &mut drop);
        }
        if smart {
            kept_copies::update_kept_smart_playlists(&self.settings, &mut drop);
        }
        dropped
    }

    // Changes the records of the kept copies of both kinds alike
    fn update_all_kept(&self, mut change: impl FnMut(&mut Vec<String>)) {
        kept_copies::update_kept_playlists(&self.settings, &mut change);
        kept_copies::update_kept_smart_playlists(&self.settings, &mut change);
    }

    // Whether a saved playlist is gone, as one deleted while the queue
    // loads in its place, which isn't written again. The queue never is
    fn is_gone(&self, name: &str) -> bool {
        !name.is_empty() && !exists_in(&self.dir, name)
    }

    // Whether a playlist of a kind has the name, as its file is there
    pub(crate) fn has(&self, name: &str, kind: Kind) -> bool {
        file_in(&self.dir, name, kind).is_some_and(|path| path.is_file())
    }

    // Drops the name from the kept copies of the playlists, `playlists`,
    // and of the smart playlists, `smart`, of a kind no file has the name
    // of: what one deleted outside the app left, which `retain()` drops at
    // the next start. A playlist that takes the name would be kept then,
    // or one of the other kind renamed with it, as both kinds share the
    // names of their copies. Gives the name if it was kept, for the window
    // to forget its copy's record, as for one no longer kept, see
    // `Window::forget_copies()`, unless it's kept still, see
    // `no_longer_kept()`
    fn drop_kept_left(&self, name: &str, playlists: bool, smart: bool) -> Vec<String> {
        if self.drop_kept(name, playlists, smart) {
            self.no_longer_kept(vec![name.to_string()])
        } else {
            Vec::new()
        }
    }

    // Those of the names dropped from one kind's kept copies that the other
    // kind's don't keep: a copy's record goes by its name, which the other
    // kind's can keep for a live playlist, while the dropped one was left
    // by a playlist deleted outside the app
    fn no_longer_kept(&self, mut names: Vec<String>) -> Vec<String> {
        names.retain(|name| !kept_copies::is_kept(&self.settings, name));
        names
    }

    // Puts the tracks that moved, by the URIs they had, in their places in
    // a playlist that isn't selected, whose tracks are only in its file,
    // which is read as it is now: in its order from before a shuffle first,
    // as its tracks are put back in that order by their URIs, and for the
    // queue among its marked tracks, and where playback was in it, then in
    // its file. A crash in between leaves the file's tracks missing, to be
    // found again, which moves nothing else twice, rather than the order,
    // the marks or the point at the old places for good. Fails before the
    // file is written if the playlist can't be read, or its order or its
    // marks read or written
    pub(crate) fn relocate(
        &self,
        name: &str,
        moved: &HashMap<String, gio::File>,
    ) -> Result<(), glib::Error> {
        let files = load_in(&self.dir, name).ok_or_else(|| unreadable_error(name))?;
        relocate_unshuffled_in(&self.dir, name, moved)?;
        if name.is_empty() {
            relocate_picked_in(&self.dir, moved)?;
        }
        self.relocate_point(name, moved);
        write_in(&self.dir, name, &relocated(files, moved))
    }

    // The same for the selected playlist, `name`, whose tracks in the queue
    // moved: its file is written from them, `files` and `picks`, as by
    // `save_queue()`, after its order from before a shuffle and its point,
    // which are only logged if they fail, as the tracks moved already. A
    // saved playlist that's gone is left alone. Gives whether it was saved,
    // or tried to be
    pub(crate) fn relocate_loaded(
        &self,
        name: &str,
        moved: &HashMap<String, gio::File>,
        files: &[gio::File],
        picks: Option<&[Pick]>,
    ) -> bool {
        if self.is_gone(name) {
            return false;
        }
        if let Err(e) = relocate_unshuffled_in(&self.dir, name, moved) {
            warn!("Unable to save the order of '{name}' from before it was shuffled: {e}");
        }
        self.relocate_point(name, moved);
        self.save_queue(name, files, picks)
    }

    fn relocate_point(&self, name: &str, moved: &HashMap<String, gio::File>) {
        ResumePoints::update(&self.settings, |points| points.relocate(name, moved));
    }

    // Keeps the copy of a playlist, or of a smart playlist, `smart`, in
    // the export folder, from then on
    pub(crate) fn keep_copy(&self, name: &str, smart: bool) {
        let add = |kept: &mut Vec<String>| {
            if !kept.iter().any(|kept| kept == name) {
                kept.push(name.to_string());
            }
        };
        if smart {
            kept_copies::update_kept_smart_playlists(&self.settings, add);
        } else {
            kept_copies::update_kept_playlists(&self.settings, add);
        }
    }

    // Stop Keeping Copies, in Preferences: no copy is kept from then on, of
    // the playlists or of the smart playlists, and the export folder goes
    // after them, as otherwise the next one chosen would get their copies
    // without being asked. Gives the names whose copies were kept, which
    // the window lets go of, see `Window::let_go_of_all_copies()`
    pub(crate) fn stop_keeping_all(&self) -> Vec<String> {
        let mut was_kept = Vec::new();
        self.update_all_kept(|kept| was_kept.append(kept));
        was_kept.sort();
        was_kept.dedup();
        kept_copies::store_export_folder(&self.settings, None);
        was_kept
    }

    // Drops what's kept of the saved playlists that are gone, as those
    // deleted outside the app: their points, their orders from before a
    // shuffle, whether their copies are kept and what they followed. Gives
    // the names whose copies were kept, for the window to forget their
    // records, see `drop_kept_left()`. A listing that failed isn't one
    // without playlists, and their orders couldn't be made again: then
    // nothing goes, and the error is given
    pub(crate) fn retain(&self) -> std::io::Result<Vec<String>> {
        let names = sorted_names_in(&self.dir, Kind::Playlist)?;
        ResumePoints::update(&self.settings, |points| points.retain_playlists(&names));
        retain_unshuffled_in(&self.dir, &names);
        let mut left_copies = Vec::new();
        kept_copies::update_kept_playlists(&self.settings, |kept| {
            left_copies = drop_gone(kept, &names);
        });
        self.update_followings(|followings| followings.retain_playlists(&names));
        Ok(self.no_longer_kept(left_copies))
    }

    // The same for the smart playlists, of which only whether their copies
    // are kept is kept
    pub(crate) fn retain_smart(&self) -> std::io::Result<Vec<String>> {
        let names = sorted_names_in(&self.dir, Kind::SmartPlaylist)?;
        let mut left_copies = Vec::new();
        kept_copies::update_kept_smart_playlists(&self.settings, |kept| {
            left_copies = drop_gone(kept, &names);
        });
        Ok(self.no_longer_kept(left_copies))
    }

    // Renames a smart playlist's file, then what's kept by its name: what
    // the playlists follow, the queue too, the marks in the file of the
    // queue's tracks it put in, and its kept copy's record, see
    // `rename_kept()`; the new name has been checked with `check_name()`.
    // A smart playlist that took the new name since is kept, and nothing
    // changes, which fails as `AlreadyExists`
    pub(crate) fn rename_smart(&self, name: &str, new_name: &str) -> std::io::Result<SmartRenamed> {
        crate::rule_files::rename_in(&self.dir, name, new_name)?;
        // What one deleted outside the app left, as for `rename()`
        let mut left_copies =
            self.drop_kept_left(new_name, !self.has(new_name, Kind::Playlist), true);
        left_copies.extend(self.drop_kept_left(name, !self.has(name, Kind::Playlist), false));
        let queue_followed = self.following("").is_some_and(|f| f.name == name);
        self.update_followings(|followings| followings.rename_followed(name, new_name));
        rename_picked_in(&self.dir, name, new_name);
        let kept = self.rename_kept(name, new_name, Kind::SmartPlaylist);
        Ok(SmartRenamed {
            kept,
            queue_following: queue_followed.then(|| self.following("")).flatten(),
            left_copies,
        })
    }

    // A playlist or a smart playlist, of `kind`, was renamed: its copy is
    // kept under the new name, if it was, unless that's the name of another
    // kept copy, see `colliding_copy()`. Then it's no longer kept, as it
    // can't follow the playlist, and the copy goes, see
    // `KeptRename::Collided`. A playlist of the other kind of the old name,
    // as one restored from the trash, keeps what it had
    fn rename_kept(&self, name: &str, new_name: &str, kind: Kind) -> KeptRename {
        let is_kept = match kind {
            Kind::Playlist => kept_copies::is_kept_playlist,
            Kind::SmartPlaylist => kept_copies::is_kept_smart,
        };
        if !is_kept(&self.settings, name) {
            return KeptRename::NotKept;
        }
        if let Some(other) = self.colliding_copy(name, kind, new_name) {
            self.drop_kept(name, kind == Kind::Playlist, kind == Kind::SmartPlaylist);
            return KeptRename::Collided { other };
        }
        let rename = |kept: &mut Vec<String>| {
            if let Some(kept) = kept.iter_mut().find(|kept| *kept == name) {
                *kept = new_name.to_string();
            }
        };
        match kind {
            Kind::Playlist => kept_copies::update_kept_playlists(&self.settings, rename),
            Kind::SmartPlaylist => kept_copies::update_kept_smart_playlists(&self.settings, rename),
        }
        KeptRename::Renamed
    }

    // The kept copy, other than that of the playlist `name` of `kind`, that
    // the copy of `candidate` would have the name of, on drives that ignore
    // case too: those of both kinds are in one folder. Not one of a
    // playlist deleted outside the app, see `drop_kept_left()`, whose copy
    // isn't written again
    pub(crate) fn colliding_copy(&self, name: &str, kind: Kind, candidate: &str) -> Option<String> {
        let kept_of = |kind: Kind| {
            let names = match kind {
                Kind::Playlist => kept_copies::kept_playlists(&self.settings),
                Kind::SmartPlaylist => kept_copies::kept_smart_playlists(&self.settings),
            };
            names.into_iter().map(move |kept| (kept, kind))
        };
        kept_of(Kind::Playlist)
            .chain(kept_of(Kind::SmartPlaylist))
            .filter(|(kept, kept_kind)| kept != name || *kept_kind != kind)
            .find(|(kept, kept_kind)| {
                kept_copies::copy_names_collide(kept, candidate) && self.has(kept, *kept_kind)
            })
            .map(|(kept, _)| kept)
    }

    // Empties a playlist, the selected one, whose tracks the queue no
    // longer has: its file, so that its tracks don't come back at the next
    // start, its order from before a shuffle, and what it followed, see
    // `end_following()`. A saved playlist that's gone isn't written again.
    // Gives what an Undo needs to put it back
    pub(crate) fn empty(&self, name: &str) -> Emptied {
        // The queue's marks go once what it followed ends, see
        // `end_following()`, not before: a crash in between would leave a
        // following whose tracks lost theirs
        let written = self.save_queue(name, &[], None);
        let unshuffled = load_unshuffled_in(&self.dir, name);
        drop_unshuffled_in(&self.dir, name);
        let following = self.end_following(name);
        Emptied {
            written,
            unshuffled,
            following,
        }
    }

    // The queue's file was emptied or replaced, without `empty()`, as its
    // tracks aren't read: its order from before a shuffle goes, and what it
    // followed. Its file is left as it is, for the tracks that take its
    // place once they're read, as the files Dismas is opened with at
    // startup, which leave it as it was if none can be read
    pub(crate) fn queue_started_over(&self) -> Option<Following> {
        drop_unshuffled_in(&self.dir, "");
        self.end_following("")
    }

    // The same, emptying the queue's file first, as when the queue isn't
    // restored at startup: it's gone, rather than coming back when it's
    // switched to
    pub(crate) fn restart_queue(&self) -> Option<Following> {
        save_in(&self.dir, "", &[]);
        self.queue_started_over()
    }

    // The same for a queue whose file can't be read at startup, as one
    // that root restored from a backup: the file is set aside, see
    // `set_aside_queue_in()`, rather than being written over by the tracks
    // added next, and only then does the queue start over, as its order
    // from before a shuffle, what it followed and its marks went with the
    // tracks in the file. One that can't be set aside keeps all it had.
    // Gives the file's new path, and the following that ended
    pub(crate) fn set_aside_queue(&self) -> std::io::Result<(PathBuf, Option<Following>)> {
        let aside = set_aside_queue_in(&self.dir)?;
        Ok((aside, self.queue_started_over()))
    }

    // What playing dropped tracks is about to replace of the queue, for
    // the Undo, see `put_back_queue()`: its tracks, from its file, which
    // also has those that couldn't be read, or from `loaded` if it can't
    // be read; its order from before a shuffle, the marks of the tracks
    // its smart playlists put in, whether it followed something, readable
    // by this version or not, and where playback was in it
    pub(crate) fn replaced_queue(
        &self,
        loaded: impl FnOnce() -> Option<Vec<gio::File>>,
    ) -> QueueFiles {
        QueueFiles {
            files: load_in(&self.dir, "").or_else(loaded).unwrap_or_default(),
            unshuffled: load_unshuffled_in(&self.dir, ""),
            picks: load_picked_in(&self.dir),
            followed: self.followings().has(""),
            point: ResumePoint::load(&self.settings, ""),
        }
    }

    // Puts back the queue that playing dropped tracks replaced, once what
    // it followed since ended, see `end_following()`: its order from
    // before a shuffle first, so that a crash in between can't lose it,
    // then its file, then where playback was in it, then, if it followed
    // something, the marks of its tracks. The window puts back
    // what it followed after them: a crash in between leaves marks without
    // a following, which the next start drops, rather than a following
    // whose tracks lost theirs. One that doesn't hold as it's put back, as
    // when its rule changed meanwhile, drops them as it ends. One that this
    // version can't read, as a newer Dismas started, was kept all along,
    // see `end_following()`, and gets them back too
    pub(crate) fn put_back_queue(&self, queue: &QueueFiles) {
        match &queue.unshuffled {
            Some(files) => {
                if let Err(e) = save_unshuffled_in(&self.dir, "", files) {
                    warn!("Unable to keep the order of the queue: {e}");
                }
            }
            None => drop_unshuffled_in(&self.dir, ""),
        }
        save_in(&self.dir, "", &queue.files);
        ResumePoints::update(&self.settings, |points| match &queue.point {
            Some(point) => points.set("", point.clone()),
            None => points.remove(""),
        });
        if queue.followed {
            save_picked_in(&self.dir, &queue.picks);
        }
    }

    // Where playback was in a playlist, empty for the queue
    pub(crate) fn resume_point(&self, name: &str) -> Option<ResumePoint> {
        ResumePoint::load(&self.settings, name)
    }

    // Keeps where playback is in a playlist, empty for the queue; not for
    // a saved playlist that's gone, as one deleted that still plays while
    // the queue loads in its place, whose point would come back
    pub(crate) fn set_resume_point(&self, name: &str, point: ResumePoint) {
        if self.is_gone(name) {
            return;
        }
        ResumePoints::update(&self.settings, |points| points.set(name, point));
    }

    // Whether a playlist was shuffled, and keeps the order it had before
    pub(crate) fn is_shuffled(&self, name: &str) -> bool {
        is_shuffled_in(&self.dir, name)
    }

    // The order a playlist had before it was shuffled, if it was
    pub(crate) fn unshuffled(&self, name: &str) -> Option<Vec<gio::File>> {
        load_unshuffled_in(&self.dir, name)
    }

    // Keeps the order of a playlist before it's shuffled; it's written
    // before the shuffled one, so that a crash in between can't lose it
    pub(crate) fn save_unshuffled(
        &self,
        name: &str,
        files: &[gio::File],
    ) -> Result<(), glib::Error> {
        save_unshuffled_in(&self.dir, name, files)
    }

    // Forgets the order from before a shuffle, once the order put back,
    // or sorted, is written
    pub(crate) fn drop_unshuffled(&self, name: &str) {
        drop_unshuffled_in(&self.dir, name);
    }

    // Adds the tracks that came in for the selected playlist to its order
    // from before a shuffle, if it was, before the queue's tracks are saved
    // with them, so that Unshuffle keeps them
    pub(crate) fn append_unshuffled(&self, name: &str, files: &[gio::File]) {
        if let Err(e) = append_missing_unshuffled_in(&self.dir, name, files) {
            warn!("Unable to keep the order of the playlist '{name}': {e}");
        }
    }

    // The marks of the queue's tracks that its smart playlists put in,
    // none when nothing keeps them
    pub(crate) fn picks(&self) -> Vec<Pick> {
        // Only those of a following, readable by this version or not: the
        // others are left by a crash, see `tidy_picks()`
        if !self.followings().has("") {
            return Vec::new();
        }
        load_picked_in(&self.dir)
    }

    // Keeps the marks of the queue's tracks, while the queue is selected
    // and all its tracks are in, or the file would lose those of the
    // tracks not in yet
    pub(crate) fn save_picks(&self, picks: &[Pick]) {
        save_picked_in(&self.dir, picks);
    }

    // At startup, the marks a crash left, as between a following that
    // ended and the removal of its marks, go; but not those of a following
    // this version can't read, as one a newer Dismas started, which it keeps
    pub(crate) fn tidy_picks(&self) {
        if !self.followings().has("") {
            save_picked_in(&self.dir, &[]);
        }
    }

    // Adds tracks at the end of a saved playlist that isn't selected,
    // whose tracks are only in its file
    pub(crate) fn append(&self, name: &str, files: &[gio::File]) -> Result<(), glib::Error> {
        append_in(&self.dir, name, files)
    }

    // Adds the new tracks of the smart playlist that a saved playlist that
    // isn't selected follows, those it lacks, once each, to its order from
    // before a shuffle, if it was, then to its file, so that a crash in
    // between can't leave Unshuffle without them. Gives those added. Fails
    // before anything is written if the playlist can't be read, as all the
    // tracks would seem lacked
    pub(crate) fn append_arrivals(
        &self,
        name: &str,
        files: &[gio::File],
    ) -> Result<Vec<gio::File>, glib::Error> {
        let had = load_in(&self.dir, name).ok_or_else(|| unreadable_error(name))?;
        let lacked = missing_files(&had, files);
        self.append_unshuffled(name, &lacked);
        append_missing_in(&self.dir, name, &lacked)
    }

    // The same for the queue while it isn't selected, whose new tracks are
    // marked as picked by the smart playlist it follows, `by`, first: a
    // crash in between leaves a mark on a track the queue lacks, which no
    // track takes, rather than tracks in it unmarked for good, as they
    // don't come in again. A queue that can't be read isn't one without
    // tracks, whose tracks added by hand would all be marked
    pub(crate) fn append_queue_arrivals(
        &self,
        by: &str,
        files: &[gio::File],
    ) -> Result<Vec<gio::File>, glib::Error> {
        let had = load_in(&self.dir, "").ok_or_else(|| unreadable_error(""))?;
        let lacked = missing_files(&had, files);
        if let Err(e) = append_picked_in(&self.dir, by, &lacked) {
            warn!("Unable to mark the new tracks of the queue: {e}");
        }
        append_missing_in(&self.dir, "", &lacked)
    }

    // What the playlists follow, see `Followings`
    pub(crate) fn followings(&self) -> Followings {
        Followings::load(&self.settings)
    }

    // What a playlist follows, empty for the queue
    pub(crate) fn following(&self, name: &str) -> Option<Following> {
        self.followings().get(name)
    }

    // Changes what the playlists follow, and keeps it, unless it's the same
    fn update_followings(&self, change: impl FnOnce(&mut Followings)) {
        let mut followings = self.followings();
        let before = followings.variant();
        change(&mut followings);
        if followings.variant() != before
            && let Err(e) = followings.store(&self.settings)
        {
            warn!("Unable to store the smart playlists the playlists follow: {e}");
        }
    }

    // Keeps what a playlist follows, empty for the queue. Once it stops, at
    // once, so that a crash can't leave a smart playlist's rule feeding
    // another playlist
    pub(crate) fn set_following(&self, name: &str, following: Option<&Following>) {
        self.update_followings(|followings| followings.set(name, following));
        if following.is_none() {
            gio::Settings::sync();
        }
    }

    // Ends what a playlist follows, if this version can read it: what a
    // newer one wrote is kept. For the queue, the marks of the tracks its
    // smart playlists put in go too, after the following, so that a crash
    // in between leaves the marks, which the next start drops, rather than
    // a following whose tracks lost theirs. Gives what it followed
    pub(crate) fn end_following(&self, name: &str) -> Option<Following> {
        let following = self.following(name);
        if following.is_some() {
            self.set_following(name, None);
        }
        if name.is_empty() {
            save_picked_in(&self.dir, &[]);
        }
        following
    }
}

// Drops the kept names not among the names of the playlists, and gives them
fn drop_gone(kept: &mut Vec<String>, names: &[String]) -> Vec<String> {
    let (staying, gone) = std::mem::take(kept)
        .into_iter()
        .partition(|name| names.contains(name));
    *kept = staying;
    gone
}

// What `PlaylistStore::rename()` did: whether the playlist renamed is the
// selected one, and what became of its kept copy
#[derive(Debug)]
pub(crate) struct Renamed {
    pub(crate) selected: bool,
    pub(crate) kept: KeptRename,
    // See `PlaylistStore::drop_kept_left()`
    pub(crate) left_copies: Vec<String>,
}

// What `PlaylistStore::create()` did besides making the playlist: whether
// it ended what a playlist of its name followed, and the names whose
// copies were kept that it dropped, see `PlaylistStore::drop_kept_left()`
#[derive(Debug)]
pub(crate) struct Created {
    pub(crate) following: bool,
    pub(crate) left_copies: Vec<String>,
}

// What became of the kept copy of a playlist renamed, see
// `PlaylistStore::rename_kept()`
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KeptRename {
    NotKept,
    // Kept under the new name, which the copy is to be renamed to
    Renamed,
    // No longer kept, as its new name is that of the copy of `other`
    Collided { other: String },
}

// What `PlaylistStore::rename_smart()` did: what became of the smart
// playlist's kept copy, and what the queue follows now, if it followed it
#[derive(Debug)]
pub(crate) struct SmartRenamed {
    pub(crate) kept: KeptRename,
    pub(crate) queue_following: Option<Following>,
    // See `PlaylistStore::drop_kept_left()`
    pub(crate) left_copies: Vec<String>,
}

// What's kept of the queue besides what it follows, which playing dropped
// tracks replaces, see `PlaylistStore::replaced_queue()`
#[derive(Debug)]
pub(crate) struct QueueFiles {
    pub(crate) files: Vec<gio::File>,
    // The order it had before it was shuffled, if it was
    pub(crate) unshuffled: Option<Vec<gio::File>>,
    // The tracks that the smart playlists put in, while it followed one
    pub(crate) picks: Vec<Pick>,
    // Whether it followed something, see `PlaylistStore::put_back_queue()`
    pub(crate) followed: bool,
    pub(crate) point: Option<ResumePoint>,
}

// What `PlaylistStore::delete()` did: whether the playlist deleted was
// the selected one and kept, and what it followed
#[derive(Debug, Default)]
pub(crate) struct Deleted {
    pub(crate) selected: bool,
    pub(crate) kept: bool,
    pub(crate) following: Option<Following>,
}

// What `PlaylistStore::empty()` did: whether it wrote the playlist's file,
// and the order from before a shuffle and the following that went, for
// Remove All's Undo to put them back
#[derive(Debug, Default)]
pub(crate) struct Emptied {
    pub(crate) written: bool,
    pub(crate) unshuffled: Option<Vec<gio::File>>,
    pub(crate) following: Option<Following>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search_query::{Mode, Query};

    // A store in a folder of its own, with settings kept in memory
    fn store() -> PlaylistStore {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-store-XXXXXX")).unwrap();
        PlaylistStore::new(dir, utils::test_settings())
    }

    fn files(names: &[&str]) -> Vec<gio::File> {
        names
            .iter()
            .map(|name| gio::File::for_path(format!("/music/{name}.opus")))
            .collect()
    }

    fn picks(store: &PlaylistStore) -> Vec<(String, String)> {
        load_picked_in(&store.dir)
            .into_iter()
            .map(|pick| (pick.by, pick.file.uri().to_string()))
            .collect()
    }

    fn uris(files: &[gio::File]) -> Vec<String> {
        files.iter().map(|file| file.uri().to_string()).collect()
    }

    fn following(name: &str) -> Following {
        Following {
            name: name.to_string(),
            rule: format!("composer:{name} by:track"),
            library_id: "0123".to_string(),
            last_arrival: 7,
            random_order: false,
            offered: None,
            others: Default::default(),
        }
    }

    // A playlist with its file, its order from before a shuffle and a
    // following, and for the queue, a mark
    fn filled(store: &PlaylistStore, name: &str) {
        let tracks = files(&["a", "b"]);
        if name.is_empty() {
            save_in(&store.dir, "", &tracks);
            save_picked_in(
                &store.dir,
                &[Pick {
                    by: "Bach".to_string(),
                    file: tracks[0].clone(),
                }],
            );
        } else {
            create_in(&store.dir, name, &tracks).unwrap();
        }
        save_unshuffled_in(&store.dir, name, &tracks[..1]).unwrap();
        store.set_following(name, Some(&following("Bach")));
    }

    #[test]
    fn emptying_a_playlist_drops_its_order_and_following() {
        let store = store();
        filled(&store, "");
        filled(&store, "Mix");

        let emptied = store.empty("Mix");
        assert!(emptied.written);
        assert_eq!(load_in(&store.dir, "Mix").unwrap().len(), 0);
        assert_eq!(
            emptied.unshuffled.map(|files| uris(&files)),
            Some(uris(&files(&["a"])))
        );
        assert!(!is_shuffled_in(&store.dir, "Mix"));
        assert_eq!(emptied.following, Some(following("Bach")));
        assert_eq!(store.following("Mix"), None);
        // The queue's are another playlist's
        assert_eq!(store.following(""), Some(following("Bach")));
        assert_eq!(picks(&store).len(), 1);

        // The queue's marks go with it
        let emptied = store.empty("");
        assert!(emptied.written && emptied.following.is_some());
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 0);
        assert!(!is_shuffled_in(&store.dir, ""));
        assert_eq!(store.following(""), None);
        assert!(picks(&store).is_empty());
    }

    #[test]
    fn emptying_a_playlist_that_is_gone_writes_nothing() {
        let store = store();
        save_unshuffled_in(&store.dir, "Gone", &files(&["a"])).unwrap();
        let emptied = store.empty("Gone");
        assert!(!emptied.written);
        assert!(!exists_in(&store.dir, "Gone"));
        assert!(!is_shuffled_in(&store.dir, "Gone"));
    }

    // At startup, the queue's file is left for the files Dismas was opened
    // with, unless the queue isn't restored
    #[test]
    fn a_queue_started_over_keeps_its_file_until_it_is_replaced() {
        let store = store();
        filled(&store, "");
        assert_eq!(store.queue_started_over(), Some(following("Bach")));
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 2);
        assert!(!is_shuffled_in(&store.dir, ""));
        assert_eq!(store.following(""), None);
        assert!(picks(&store).is_empty());

        filled(&store, "");
        assert_eq!(store.restart_queue(), Some(following("Bach")));
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 0);
        assert!(!is_shuffled_in(&store.dir, ""));
        assert_eq!(store.following(""), None);
    }

    // A queue whose file can't be read at startup is set aside, never over
    // one set aside before, rather than written over by the tracks added
    #[test]
    fn a_queue_that_cannot_be_read_is_set_aside() {
        let store = store();
        filled(&store, "");
        let (aside, ended) = store.set_aside_queue().unwrap();
        assert_eq!(aside, store.dir.join("queue-unreadable.m3u8"));
        assert_eq!(read_m3u(&aside).unwrap().len(), 2);
        assert_eq!(ended, Some(following("Bach")));
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 0);
        assert!(!is_shuffled_in(&store.dir, ""));
        assert_eq!(store.following(""), None);
        assert!(picks(&store).is_empty());

        save_in(&store.dir, "", &files(&["c"]));
        let (second, ended) = store.set_aside_queue().unwrap();
        assert_eq!(second, store.dir.join("queue-unreadable-2.m3u8"));
        assert_eq!(read_m3u(&second).unwrap().len(), 1);
        assert_eq!(ended, None);
        assert_eq!(read_m3u(&aside).unwrap().len(), 2);

        // One that can't be moved keeps all it had
        filled(&store, "");
        if let Some(_read_only) = ReadOnly::new(store.dir.clone()) {
            assert!(store.set_aside_queue().is_err());
            assert_eq!(load_in(&store.dir, "").unwrap().len(), 2);
            assert!(is_shuffled_in(&store.dir, ""));
            assert_eq!(store.following(""), Some(following("Bach")));
        }
    }

    // A following that a newer version wrote, which this one can't read,
    // is kept; the queue's marks still go
    #[test]
    fn a_following_this_version_cannot_read_is_kept() {
        let store = store();
        filled(&store, "");
        store.update_followings(|followings| {
            followings.set_entry(
                "",
                [("smart-playlist".to_string(), 3_u8.to_variant())].into(),
            );
        });
        assert_eq!(store.end_following(""), None);
        assert!(store.followings().has(""));
        assert!(picks(&store).is_empty());
    }

    // The queue that playing dropped tracks replaced, which followed what
    // a newer version wrote, comes back with its marks, as the following
    // they belong to stayed
    #[test]
    fn a_replaced_queue_that_followed_what_this_version_cannot_read_gets_its_marks_back() {
        let store = store();
        filled(&store, "");
        store.update_followings(|followings| {
            followings.set_entry(
                "",
                [("smart-playlist".to_string(), 3_u8.to_variant())].into(),
            );
        });
        let replaced = store.replaced_queue(|| panic!("the file can be read"));

        // The dropped tracks, then their Undo, which ends what they
        // followed, see `Window::undo_replace()`
        store.end_following("");
        save_in(&store.dir, "", &files(&["x"]));
        assert_eq!(store.end_following(""), None);

        store.put_back_queue(&replaced);
        assert!(store.followings().has(""));
        assert_eq!(
            picks(&store),
            [("Bach".to_string(), files(&["a"])[0].uri().to_string())]
        );
    }

    fn point(uri: &str) -> ResumePoint {
        ResumePoint {
            uri: uri.to_string(),
            index: 1,
            position: 30,
        }
    }

    fn resume_point(store: &PlaylistStore, name: &str) -> Option<ResumePoint> {
        ResumePoint::load(&store.settings, name)
    }

    fn kept_smart(store: &PlaylistStore) -> Vec<String> {
        kept_copies::kept_smart_playlists(&store.settings)
    }

    fn keep_smart(store: &PlaylistStore, names: &[&str]) {
        kept_copies::update_kept_smart_playlists(&store.settings, |kept| {
            kept.extend(names.iter().map(ToString::to_string));
        });
    }

    #[test]
    fn a_new_playlist_takes_nothing_a_playlist_of_its_name_left() {
        let store = store();
        // As one deleted outside the app, with all that's kept of it, and
        // a smart playlist of the name, as both kinds share the names of
        // their copies
        filled(&store, "Mix");
        kept_of(&store, "Mix");
        keep_smart(&store, &["Mix"]);
        std::fs::remove_file(path_in(&store.dir, "Mix").unwrap()).unwrap();
        let created = store.create("Mix", &files(&["c"])).unwrap();
        assert!(created.following);
        assert_eq!(created.left_copies, ["Mix"]);
        assert_eq!(
            uris(&load_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c"]))
        );
        assert!(!is_shuffled_in(&store.dir, "Mix"));
        assert_eq!(store.following("Mix"), None);
        assert_eq!(resume_point(&store, "Mix"), None);
        assert!(kept(&store).is_empty() && kept_smart(&store).is_empty());

        // One that took the name since is kept
        let error = store.create("Mix", &[]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(load_in(&store.dir, "Mix").unwrap().len(), 1);
        // The queue isn't a saved playlist
        assert!(store.create("", &[]).is_err());
        let created = store.create("New", &[]).unwrap();
        assert!(!created.following && created.left_copies.is_empty());

        // A smart playlist that's there keeps its copy, and its record,
        // also when the name was kept for a playlist of its name that's gone
        smart_playlist(&store, "Bach");
        keep_smart(&store, &["Bach"]);
        kept_copies::update_kept_playlists(&store.settings, |kept| kept.push("Bach".to_string()));
        assert!(store.create("Bach", &[]).unwrap().left_copies.is_empty());
        assert!(kept(&store).is_empty());
        assert_eq!(kept_smart(&store), ["Bach"]);
    }

    #[test]
    fn a_new_smart_playlist_takes_no_copy_a_playlist_of_its_name_left() {
        let store = store();
        kept_of(&store, "Mix");
        keep_smart(&store, &["Mix"]);
        let query = Query::parse("composer:bach", Mode::Rule);
        let rule = SmartRule::new(&query).unwrap();
        assert_eq!(store.create_smart("Mix", &rule).unwrap(), ["Mix"]);
        assert!(store.has("Mix", Kind::SmartPlaylist));
        assert!(kept(&store).is_empty() && kept_smart(&store).is_empty());

        // One that took the name since is kept
        let error = store.create_smart("Mix", &rule).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    }

    #[test]
    fn a_queue_saved_as_a_playlist_goes_on_as_the_queue_would() {
        let store = store();
        filled(&store, "");
        ResumePoints::update(&store.settings, |points| points.set("", point("file:///a")));
        let queue = load_in(&store.dir, "").unwrap();
        store.save_queue_as("Mine", &queue).unwrap();
        assert_eq!(uris(&load_in(&store.dir, "Mine").unwrap()), uris(&queue));
        assert_eq!(
            load_unshuffled_in(&store.dir, "Mine").map(|files| uris(&files)),
            Some(uris(&files(&["a"])))
        );
        assert_eq!(resume_point(&store, "Mine"), Some(point("file:///a")));
        assert_eq!(store.following("Mine"), following("Bach").copied());

        // Not an endless smart playlist's, which only the queue follows,
        // nor an order from before a shuffle that the queue doesn't have
        let endless = Following {
            rule: "composer:bach limit:2h by:track".to_string(),
            ..following("Bach")
        };
        store.set_following("", Some(&endless));
        drop_unshuffled_in(&store.dir, "");
        store.save_queue_as("Endless", &queue).unwrap();
        assert_eq!(store.following("Endless"), None);
        assert!(!is_shuffled_in(&store.dir, "Endless"));
    }

    fn kept(store: &PlaylistStore) -> Vec<String> {
        kept_copies::kept_playlists(&store.settings)
    }

    #[test]
    fn a_renamed_playlist_keeps_all_it_had() {
        let store = store();
        filled(&store, "Mix");
        ResumePoints::update(&store.settings, |points| {
            points.set("Mix", point("file:///a"));
        });
        kept_copies::update_kept_playlists(&store.settings, |kept| kept.push("Mix".to_string()));
        store.select("Mix");

        let renamed = store.rename("Mix", " Mine ").unwrap();
        assert!(renamed.selected);
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert!(!exists_in(&store.dir, "Mix"));
        assert_eq!(load_in(&store.dir, "Mine").unwrap().len(), 2);
        assert!(is_shuffled_in(&store.dir, "Mine") && !is_shuffled_in(&store.dir, "Mix"));
        assert_eq!(resume_point(&store, "Mine"), Some(point("file:///a")));
        assert_eq!(resume_point(&store, "Mix"), None);
        assert_eq!(store.following("Mine"), Some(following("Bach")));
        assert_eq!(store.following("Mix"), None);
        assert_eq!(kept(&store), ["Mine"]);
        assert_eq!(store.selected(), "Mine");

        // Another one, which isn't selected nor kept
        create_in(&store.dir, "Other", &[]).unwrap();
        let renamed = store.rename("Other", "Others").unwrap();
        assert!(!renamed.selected);
        assert_eq!(renamed.kept, KeptRename::NotKept);
        assert!(renamed.left_copies.is_empty());
        assert_eq!(store.selected(), "Mine");
    }

    #[test]
    fn a_renamed_playlist_takes_nothing_a_playlist_of_its_new_name_left() {
        let store = store();
        // As playlists deleted outside the app, of both kinds, one of the
        // new name, and a smart one of the old name
        kept_of(&store, "Gone");
        keep_smart(&store, &["Gone", "Other"]);
        create_in(&store.dir, "Other", &[]).unwrap();

        let renamed = store.rename("Other", "Gone").unwrap();
        // Not kept, as only the smart playlist that's gone was
        assert_eq!(renamed.kept, KeptRename::NotKept);
        assert_eq!(renamed.left_copies, ["Gone", "Other"]);
        assert_eq!(resume_point(&store, "Gone"), None);
        assert!(kept(&store).is_empty() && kept_smart(&store).is_empty());

        // A kept one, whose copy's record is kept, though the name a smart
        // playlist deleted outside the app left goes
        create_in(&store.dir, "Other", &[]).unwrap();
        kept_copies::update_kept_playlists(&store.settings, |kept| kept.push("Other".to_string()));
        keep_smart(&store, &["Other"]);
        let renamed = store.rename("Other", "New").unwrap();
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert!(renamed.left_copies.is_empty());
        assert_eq!(kept(&store), ["New"]);
        assert!(kept_smart(&store).is_empty());
    }

    // The copy of a kept playlist renamed is renamed with it, even if one
    // deleted outside the app had the name its copy would take
    #[test]
    fn a_kept_copy_is_renamed_over_one_a_playlist_deleted_left() {
        let store = store();
        create_in(&store.dir, "Mix", &[]).unwrap();
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Mix".to_string(), "TRIP".to_string()]);
        });
        let renamed = store.rename("Mix", "Trip").unwrap();
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert_eq!(kept(&store), ["Trip", "TRIP"]);
    }

    #[test]
    fn a_rename_onto_a_name_taken_since_changes_nothing() {
        let store = store();
        filled(&store, "Mix");
        create_in(&store.dir, "Taken", &[]).unwrap();
        store.select("Mix");
        let error = store.rename("Mix", "Taken").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(load_in(&store.dir, "Mix").unwrap().len(), 2);
        assert_eq!(store.following("Mix"), Some(following("Bach")));
        assert_eq!(store.selected(), "Mix");
        // Nor can the queue be renamed, or a playlist renamed to it
        assert!(store.rename("", "Queue").is_err());
        assert!(store.rename("Mix", " ").is_err());
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 0);
    }

    // The copy of a playlist renamed to a name whose copy another kept
    // playlist has, on a drive that ignores case, is no longer kept
    #[test]
    fn a_kept_copy_that_would_replace_another_is_let_go() {
        let store = store();
        create_in(&store.dir, "Mix", &[]).unwrap();
        create_in(&store.dir, "Other", &[]).unwrap();
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Mix".to_string(), "Other".to_string()]);
        });
        let renamed = store.rename("Mix", "OTHER").unwrap();
        assert_eq!(
            renamed.kept,
            KeptRename::Collided {
                other: "Other".to_string()
            }
        );
        assert_eq!(kept(&store), ["Other"]);
        assert!(exists_in(&store.dir, "OTHER"));
    }

    #[test]
    fn a_forgotten_playlist_leaves_nothing_behind() {
        let store = store();
        filled(&store, "Mix");
        filled(&store, "");
        for name in ["Mix", ""] {
            ResumePoints::update(&store.settings, |points| {
                points.set(name, point("file:///a"));
            });
        }
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Mix".to_string(), "Other".to_string()]);
        });
        store.select("Mix");

        let deleted = store.forget("Mix");
        assert!(deleted.selected);
        assert!(deleted.kept);
        assert_eq!(deleted.following, Some(following("Bach")));
        assert!(!is_shuffled_in(&store.dir, "Mix"));
        assert_eq!(resume_point(&store, "Mix"), None);
        assert_eq!(store.following("Mix"), None);
        assert_eq!(kept(&store), ["Other"]);
        // The window switches to the queue, which kept all it had
        assert_eq!(store.selected(), "Mix");
        assert!(is_shuffled_in(&store.dir, ""));
        assert!(resume_point(&store, "").is_some());
        assert_eq!(store.following(""), Some(following("Bach")));
        assert_eq!(picks(&store).len(), 1);

        // Another playlist, neither selected nor kept
        filled(&store, "Other mix");
        let deleted = store.forget("Other mix");
        assert!(!deleted.selected);
        assert!(!deleted.kept);
        assert_eq!(kept(&store), ["Other"]);
    }

    #[test]
    fn a_playlist_that_cannot_be_trashed_keeps_all_it_had() {
        let store = store();
        filled(&store, "");
        // The queue can't be deleted, nor a playlist that has no file
        store.set_following("Gone", Some(&following("Bach")));
        kept_copies::update_kept_playlists(&store.settings, |kept| kept.push("Gone".to_string()));
        assert!(store.delete("").is_err());
        assert!(store.delete("Gone").is_err());
        assert_eq!(load_in(&store.dir, "").unwrap().len(), 2);
        assert_eq!(store.following(""), Some(following("Bach")));
        assert_eq!(store.following("Gone"), Some(following("Bach")));
        assert_eq!(kept(&store), ["Gone"]);
        assert!(store.delete_smart("Gone").is_err());
        assert_eq!(kept(&store), ["Gone"]);
    }

    // Of a kind whose file is gone, as one deleted outside the app left,
    // the other kind's goes too
    #[test]
    fn a_copy_is_no_longer_kept_of_either_kind() {
        let store = store();
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Mix".to_string(), "Bach".to_string()]);
        });
        keep_smart(&store, &["Bach"]);
        assert!(store.stop_keeping("Bach", Kind::SmartPlaylist));
        assert!(kept_smart(&store).is_empty());
        assert_eq!(kept(&store), ["Mix"]);
        assert!(!store.stop_keeping("Bach", Kind::SmartPlaylist));
        assert!(store.stop_keeping("Mix", Kind::Playlist));
        assert!(kept(&store).is_empty());
    }

    // A file of each kind with one name, as from the trash: what's done to
    // the one that isn't kept leaves the kept copy of the other
    #[test]
    fn a_name_of_both_kinds_keeps_the_copy_of_the_kept_one() {
        let store = store();
        create_in(&store.dir, "Bach", &[]).unwrap();
        let smart_file = file_in(&store.dir, "Bach", Kind::SmartPlaylist).unwrap();
        std::fs::write(&smart_file, "").unwrap();
        keep_smart(&store, &["Bach"]);

        // Its copy isn't kept for the playlist too, as both would write it
        assert_eq!(
            store
                .colliding_copy("Bach", Kind::Playlist, "Bach")
                .as_deref(),
            Some("Bach")
        );
        assert_eq!(
            store.colliding_copy("Bach", Kind::SmartPlaylist, "Bach"),
            None
        );
        assert!(!store.stop_keeping("Bach", Kind::Playlist));
        assert_eq!(kept_smart(&store), ["Bach"]);

        // Renamed, the playlist takes nothing of the smart playlist's
        let renamed = store.rename("Bach", "Mix").unwrap();
        assert_eq!(renamed.kept, KeptRename::NotKept);
        assert_eq!(kept_smart(&store), ["Bach"]);
        assert!(kept(&store).is_empty());
        rename_in(&store.dir, "Mix", "Bach").unwrap();

        // Deleted, it leaves the smart playlist's copy kept, and so gives
        // none to remove
        std::fs::remove_file(path_in(&store.dir, "Bach").unwrap()).unwrap();
        assert!(!store.forget("Bach").kept);
        assert_eq!(kept_smart(&store), ["Bach"]);

        // A copy kept of a playlist deleted outside the app collides with
        // none, as it isn't written again
        std::fs::remove_file(smart_file).unwrap();
        assert_eq!(store.colliding_copy("Bach", Kind::Playlist, "Bach"), None);
    }

    // What's kept of a playlist, `name`, besides its file
    fn kept_of(store: &PlaylistStore, name: &str) {
        save_unshuffled_in(&store.dir, name, &files(&["a"])).unwrap();
        ResumePoints::update(&store.settings, |points| {
            points.set(name, point("file:///a"));
        });
        store.set_following(name, Some(&following("Bach")));
        if !name.is_empty() {
            kept_copies::update_kept_playlists(&store.settings, |kept| {
                kept.push(name.to_string());
            });
        }
    }

    #[test]
    fn what_playlists_deleted_outside_the_app_left_goes() {
        let store = store();
        create_in(&store.dir, "Mix", &[]).unwrap();
        for name in ["", "Mix", "Gone"] {
            kept_of(&store, name);
        }
        // A smart playlist's file, which only its name matters to here
        std::fs::write(store.dir.join("playlists/Bach.rule"), "").unwrap();
        kept_copies::update_kept_smart_playlists(&store.settings, |kept| {
            kept.extend(["Bach".to_string(), "Gone smart".to_string()]);
        });

        // Not "Bach", which the smart playlists keep, nor yet "Gone smart",
        // as a copy's record goes by its name
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Bach".to_string(), "Gone smart".to_string()]);
        });
        assert_eq!(store.retain().unwrap(), ["Gone"]);
        for name in ["", "Mix"] {
            assert!(is_shuffled_in(&store.dir, name));
            assert!(resume_point(&store, name).is_some());
            assert!(store.following(name).is_some());
        }
        assert!(!is_shuffled_in(&store.dir, "Gone"));
        assert_eq!(resume_point(&store, "Gone"), None);
        assert_eq!(store.following("Gone"), None);
        assert_eq!(kept(&store), ["Mix"]);

        assert_eq!(store.retain_smart().unwrap(), ["Gone smart"]);
        assert_eq!(kept_copies::kept_smart_playlists(&store.settings), ["Bach"]);
    }

    #[test]
    fn nothing_goes_when_the_playlists_cannot_be_listed() {
        let store = store();
        kept_of(&store, "Mix");
        kept_copies::update_kept_smart_playlists(&store.settings, |kept| {
            kept.push("Bach".to_string());
        });
        // Not a folder, which fails the listing
        std::fs::write(store.dir.join("playlists"), "").unwrap();

        assert!(store.retain().is_err());
        assert!(store.retain_smart().is_err());
        assert!(is_shuffled_in(&store.dir, "Mix"));
        assert!(resume_point(&store, "Mix").is_some());
        assert!(store.following("Mix").is_some());
        assert_eq!(kept(&store), ["Mix"]);
        assert_eq!(kept_copies::kept_smart_playlists(&store.settings), ["Bach"]);
    }

    // `a` moved to `c`, by its URI
    fn moved() -> HashMap<String, gio::File> {
        let [a, c] = <[gio::File; 2]>::try_from(files(&["a", "c"])).unwrap();
        HashMap::from([(a.uri().to_string(), c)])
    }

    #[test]
    fn a_playlist_not_selected_has_what_moved_found_in_all_it_keeps() {
        let store = store();
        for name in ["", "Mix"] {
            filled(&store, name);
            ResumePoints::update(&store.settings, |points| {
                points.set(name, point(files(&["a"])[0].uri().as_str()));
            });
            store.relocate(name, &moved()).unwrap();
            assert_eq!(
                uris(&load_in(&store.dir, name).unwrap()),
                uris(&files(&["c", "b"]))
            );
            assert_eq!(
                uris(&load_unshuffled_in(&store.dir, name).unwrap()),
                uris(&files(&["c"]))
            );
            assert_eq!(
                resume_point(&store, name).unwrap().uri,
                files(&["c"])[0].uri().as_str()
            );
        }
        assert_eq!(
            picks(&store),
            [("Bach".to_string(), uris(&files(&["c"]))[0].clone())]
        );

        // One that's gone isn't made again
        assert!(store.relocate("Gone", &moved()).is_err());
        assert!(!exists_in(&store.dir, "Gone"));
    }

    // A folder that can't be written to, as on a full or read-only drive,
    // until the guard goes. None where its mode doesn't stop writes, as for
    // root, who runs the tests in CI's container
    struct ReadOnly(PathBuf);

    impl ReadOnly {
        fn new(dir: PathBuf) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
            let guard = Self(dir);
            let probe = guard.0.join("probe");
            if std::fs::write(&probe, "").is_ok() {
                let _ = std::fs::remove_file(probe);
                return None;
            }
            Some(guard)
        }
    }

    impl Drop for ReadOnly {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o755));
        }
    }

    // A file that can't be read, until the guard goes. None where its mode
    // doesn't stop reads, as for root, who runs the tests in CI's container
    struct Unreadable(PathBuf);

    impl Unreadable {
        fn new(path: PathBuf) -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            let guard = Self(path);
            std::fs::read(&guard.0).is_err().then_some(guard)
        }
    }

    impl Drop for Unreadable {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o644));
        }
    }

    // A move that would leave the tracks' order from before a shuffle, or
    // their marks, at the old places for good waits until they can be read
    #[test]
    fn a_move_waits_for_what_cannot_be_read() {
        let store = store();
        filled(&store, "Mix");
        filled(&store, "");
        {
            let order = unshuffled_path_in(&store.dir, "Mix").unwrap();
            let Some(_unreadable) = Unreadable::new(order) else {
                return;
            };
            assert!(store.relocate("Mix", &moved()).is_err());
            assert_eq!(
                uris(&load_in(&store.dir, "Mix").unwrap()),
                uris(&files(&["a", "b"]))
            );
        }
        {
            let Some(_unreadable) = Unreadable::new(picked_path(&store.dir)) else {
                return;
            };
            assert!(store.relocate("", &moved()).is_err());
            assert_eq!(
                uris(&load_in(&store.dir, "").unwrap()),
                uris(&files(&["a", "b"]))
            );
        }

        store.relocate("Mix", &moved()).unwrap();
        store.relocate("", &moved()).unwrap();
        for name in ["Mix", ""] {
            assert_eq!(
                uris(&load_in(&store.dir, name).unwrap()),
                uris(&files(&["c", "b"]))
            );
            assert_eq!(
                uris(&load_unshuffled_in(&store.dir, name).unwrap()),
                uris(&files(&["c"]))
            );
        }
        assert_eq!(
            picks(&store),
            [("Bach".to_string(), uris(&files(&["c"]))[0].clone())]
        );
    }

    #[test]
    fn a_move_that_failed_is_finished_by_the_next() {
        let store = store();
        filled(&store, "Mix");
        let a = files(&["a"])[0].uri().to_string();
        ResumePoints::update(&store.settings, |points| points.set("Mix", point(&a)));

        // The file can't be written, which leaves its tracks missing
        let Some(read_only) = ReadOnly::new(store.dir.join("playlists")) else {
            return;
        };
        assert!(store.relocate("Mix", &moved()).is_err());
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c"]))
        );
        assert_eq!(
            uris(&load_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["a", "b"]))
        );
        assert_eq!(
            resume_point(&store, "Mix").unwrap().uri,
            files(&["c"])[0].uri().as_str()
        );
        drop(read_only);

        // Found again, and moved where it wasn't
        store.relocate("Mix", &moved()).unwrap();
        assert_eq!(
            uris(&load_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c", "b"]))
        );
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c"]))
        );
        assert_eq!(
            resume_point(&store, "Mix").unwrap().uri,
            files(&["c"])[0].uri().as_str()
        );

        // The queue's marks that can't be written keep its file as it was
        filled(&store, "");
        let read_only = ReadOnly::new(store.dir.join("picked")).unwrap();
        assert!(store.relocate("", &moved()).is_err());
        assert_eq!(
            uris(&load_in(&store.dir, "").unwrap()),
            uris(&files(&["a", "b"]))
        );
        drop(read_only);
        store.relocate("", &moved()).unwrap();
        assert_eq!(picks(&store)[0].1, files(&["c"])[0].uri().as_str());
    }

    #[test]
    fn the_selected_playlist_is_saved_from_its_moved_tracks() {
        let store = store();
        filled(&store, "Mix");
        ResumePoints::update(&store.settings, |points| {
            points.set("Mix", point(files(&["a"])[0].uri().as_str()));
        });
        let tracks = files(&["c", "b"]);
        assert!(store.relocate_loaded("Mix", &moved(), &tracks, None));
        assert_eq!(uris(&load_in(&store.dir, "Mix").unwrap()), uris(&tracks));
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c"]))
        );
        assert_eq!(
            resume_point(&store, "Mix").unwrap().uri,
            files(&["c"])[0].uri().as_str()
        );

        // One deleted while the queue loads in its place isn't written
        // again, nor its point moved
        ResumePoints::update(&store.settings, |points| {
            points.set("Gone", point(files(&["a"])[0].uri().as_str()));
        });
        assert!(!store.relocate_loaded("Gone", &moved(), &tracks, None));
        assert!(!exists_in(&store.dir, "Gone"));
        assert_eq!(
            resume_point(&store, "Gone").unwrap().uri,
            files(&["a"])[0].uri().as_str()
        );
    }

    fn smart_playlist(store: &PlaylistStore, name: &str) {
        let path = store.dir.join(format!("playlists/{name}.rule"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn a_renamed_smart_playlist_is_followed_under_its_new_name() {
        let store = store();
        smart_playlist(&store, "Bach");
        filled(&store, "");
        filled(&store, "Mix");
        create_in(&store.dir, "Other", &[]).unwrap();
        store.set_following("Other", Some(&following("Händel")));
        kept_copies::update_kept_smart_playlists(&store.settings, |kept| {
            kept.push("Bach".to_string());
        });

        let renamed = store.rename_smart("Bach", "JS Bach").unwrap();
        let js_bach = Some(Following {
            name: "JS Bach".to_string(),
            ..following("Bach")
        });
        assert!(!store.dir.join("playlists/Bach.rule").exists());
        assert!(store.dir.join("playlists/JS Bach.rule").exists());
        assert_eq!(renamed.queue_following, js_bach);
        assert_eq!(store.following(""), js_bach);
        assert_eq!(store.following("Mix"), js_bach);
        assert_eq!(store.following("Other"), Some(following("Händel")));
        assert_eq!(picks(&store)[0].0, "JS Bach");
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert_eq!(
            kept_copies::kept_smart_playlists(&store.settings),
            ["JS Bach"]
        );

        // The queue followed another one
        let renamed = store.rename_smart("JS Bach", "Bach").unwrap();
        assert!(renamed.queue_following.is_some());
        store.set_following("", Some(&following("Händel")));
        smart_playlist(&store, "Händel");
        let renamed = store.rename_smart("Bach", "J. S. Bach").unwrap();
        assert_eq!(renamed.queue_following, None);
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert!(renamed.left_copies.is_empty());

        // Onto the name of a playlist deleted outside the app, which one
        // of the old name was too: the copy's record of the old name is the
        // smart playlist's, which its copy keeps as it's renamed
        kept_copies::update_kept_playlists(&store.settings, |kept| {
            kept.extend(["Gone".to_string(), "J. S. Bach".to_string()]);
        });
        let renamed = store.rename_smart("J. S. Bach", "Gone").unwrap();
        assert_eq!(renamed.left_copies, ["Gone"]);
        assert_eq!(renamed.kept, KeptRename::Renamed);
        assert!(kept(&store).is_empty());
        assert_eq!(kept_smart(&store), ["Gone"]);
    }

    #[test]
    fn a_smart_playlist_renamed_onto_a_name_taken_since_keeps_all_it_had() {
        let store = store();
        smart_playlist(&store, "Bach");
        smart_playlist(&store, "Taken");
        filled(&store, "");
        let error = store.rename_smart("Bach", "Taken").unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert!(store.dir.join("playlists/Bach.rule").exists());
        assert_eq!(store.following(""), Some(following("Bach")));
        assert_eq!(picks(&store)[0].0, "Bach");
    }

    // Stop Keeping Copies forgets the smart playlists kept too, or the
    // next export folder chosen would get their copies unasked
    #[test]
    fn stop_keeping_copies_forgets_both_kinds() {
        let store = store();
        let folder = crate::library::MusicFolder::new(PathBuf::from("/nonexistent/export"));
        kept_copies::store_export_folder(&store.settings, Some(&folder));
        store.keep_copy("Bach", true);
        store.keep_copy("Bach", true);
        assert_eq!(kept_copies::kept_smart_playlists(&store.settings), ["Bach"]);
        assert!(kept(&store).is_empty());
        store.keep_copy("Mix", false);
        assert_eq!(kept(&store), ["Mix"]);

        assert_eq!(store.stop_keeping_all(), ["Bach", "Mix"]);
        assert!(kept_copies::export_folder(&store.settings).is_none());
        assert!(kept(&store).is_empty());
        assert!(kept_copies::kept_smart_playlists(&store.settings).is_empty());
        assert!(store.stop_keeping_all().is_empty());
    }

    #[test]
    fn a_replaced_queue_comes_back_with_all_it_had() {
        let store = store();
        filled(&store, "");
        ResumePoints::update(&store.settings, |points| {
            points.set("", point("file:///a"));
        });
        let replaced = store.replaced_queue(|| panic!("the file can be read"));
        assert_eq!(uris(&replaced.files), uris(&files(&["a", "b"])));

        // The dropped tracks, which followed nothing
        store.end_following("");
        save_in(&store.dir, "", &files(&["x"]));
        drop_unshuffled_in(&store.dir, "");
        ResumePoints::update(&store.settings, |points| points.remove(""));

        store.put_back_queue(&replaced);
        assert_eq!(
            uris(&load_in(&store.dir, "").unwrap()),
            uris(&files(&["a", "b"]))
        );
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "").unwrap()),
            uris(&files(&["a"]))
        );
        assert_eq!(resume_point(&store, "").unwrap().uri, "file:///a");
        assert_eq!(picks(&store).len(), 1);
        // What it followed is put back by the window, after the marks
        assert_eq!(store.following(""), None);
    }

    #[test]
    fn a_replaced_queue_that_followed_nothing_gets_no_marks_back() {
        let store = store();
        // A queue whose file can't be read, as a folder, is taken from the
        // player
        let path = path_in(&store.dir, "").unwrap();
        std::fs::create_dir(&path).unwrap();
        let replaced = store.replaced_queue(|| Some(files(&["a"])));
        assert_eq!(uris(&replaced.files), uris(&files(&["a"])));
        assert_eq!(replaced.unshuffled, None);
        assert_eq!(replaced.point, None);
        std::fs::remove_dir(&path).unwrap();

        // The dropped tracks were shuffled, and had a point
        filled(&store, "");
        ResumePoints::update(&store.settings, |points| {
            points.set("", point("file:///b"));
        });
        store.put_back_queue(&replaced);
        assert_eq!(
            uris(&load_in(&store.dir, "").unwrap()),
            uris(&files(&["a"]))
        );
        assert!(!is_shuffled_in(&store.dir, ""));
        assert_eq!(resume_point(&store, "Mix"), None);
        assert_eq!(resume_point(&store, ""), None);
        // Those the dropped tracks' following left are ended by the window
        // first, see `end_following()`
        assert_eq!(picks(&store).len(), 1);
    }

    #[test]
    fn a_playlist_that_is_gone_keeps_no_point() {
        let store = store();
        store.set_resume_point("Gone", point("file:///a"));
        assert_eq!(store.resume_point("Gone"), None);
        create_in(&store.dir, "Mix", &[]).unwrap();
        for name in ["", "Mix"] {
            store.set_resume_point(name, point("file:///a"));
            assert_eq!(store.resume_point(name), Some(point("file:///a")));
        }
    }

    #[test]
    fn new_tracks_go_into_the_order_before_a_shuffle_too() {
        let store = store();
        filled(&store, "Mix");
        let added = store.append_arrivals("Mix", &files(&["b", "c"])).unwrap();
        assert_eq!(uris(&added), uris(&files(&["c"])));
        assert_eq!(
            uris(&load_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["a", "b", "c"]))
        );
        // Only those the playlist lacked, as `b` didn't come in
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["a", "c"]))
        );

        // Not into one that isn't shuffled, which it would make shuffled
        create_in(&store.dir, "Other", &[]).unwrap();
        store.append_arrivals("Other", &files(&["a"])).unwrap();
        assert!(!store.is_shuffled("Other"));
    }

    #[test]
    fn new_tracks_of_the_queue_are_marked() {
        let store = store();
        filled(&store, "");
        let added = store
            .append_queue_arrivals("Bach", &files(&["b", "c", "c"]))
            .unwrap();
        assert_eq!(uris(&added), uris(&files(&["c"])));
        assert_eq!(
            uris(&load_in(&store.dir, "").unwrap()),
            uris(&files(&["a", "b", "c"]))
        );
        let marked: Vec<String> = picks(&store).into_iter().map(|(_, uri)| uri).collect();
        assert_eq!(marked, uris(&files(&["a", "c"])));
    }

    // As all its tracks would seem new: those of the queue added by hand
    // would be marked, and those of a playlist added to its order again
    #[test]
    fn nothing_comes_into_a_playlist_that_cannot_be_read() {
        let store = store();
        filled(&store, "Mix");
        filled(&store, "");
        let Some(_mix) = Unreadable::new(path_in(&store.dir, "Mix").unwrap()) else {
            return;
        };
        let Some(_queue) = Unreadable::new(path_in(&store.dir, "").unwrap()) else {
            return;
        };
        assert!(store.append_arrivals("Mix", &files(&["b", "c"])).is_err());
        assert_eq!(
            uris(&load_unshuffled_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["a"]))
        );
        assert!(
            store
                .append_queue_arrivals("Händel", &files(&["b", "c"]))
                .is_err()
        );
        assert_eq!(picks(&store).len(), 1);
    }

    #[test]
    fn marks_without_a_following_go_at_startup() {
        let store = store();
        filled(&store, "");
        store.tidy_picks();
        assert_eq!(picks(&store).len(), 1);
        store.set_following("", None);
        store.tidy_picks();
        assert!(picks(&store).is_empty());
    }

    #[test]
    fn a_playlist_is_selected_by_its_name() {
        let store = store();
        assert_eq!(store.selected(), "");
        store.select("Mix");
        assert_eq!(store.selected(), "Mix");
        store.select("");
        assert_eq!(store.selected(), "");
    }

    #[test]
    fn the_queue_is_saved_with_its_marks() {
        let store = store();
        let queue = files(&["a", "b"]);
        let marked = [Pick {
            by: "Bach".to_string(),
            file: queue[1].clone(),
        }];
        assert!(store.save_queue("", &queue, Some(&marked)));
        assert_eq!(uris(&load_in(&store.dir, "").unwrap()), uris(&queue));
        assert_eq!(picks(&store), [("Bach".to_string(), queue[1].uri().into())]);
        // Without marks, those kept stay, as while tracks are read
        assert!(store.save_queue("", &queue[..1], None));
        assert_eq!(uris(&load_in(&store.dir, "").unwrap()), uris(&queue[..1]));
        assert_eq!(picks(&store).len(), 1);
        assert!(store.save_queue("", &queue, Some(&[])));
        assert!(picks(&store).is_empty());
    }

    // A playlist deleted while the queue loads in its place is still
    // selected meanwhile, and saving it would make it again
    #[test]
    fn a_playlist_that_is_gone_is_not_saved_again() {
        let store = store();
        assert!(!store.save_queue("Mix", &files(&["a"]), None));
        assert!(!exists_in(&store.dir, "Mix"));

        create_in(&store.dir, "Mix", &[]).unwrap();
        assert!(store.save_queue("Mix", &files(&["a"]), None));
        assert_eq!(load_in(&store.dir, "Mix").unwrap().len(), 1);
    }
}
