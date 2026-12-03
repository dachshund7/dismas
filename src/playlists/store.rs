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
use crate::resume_point::ResumePoints;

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
        if !name.is_empty() && !exists_in(&self.dir, name) {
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
    // before a shuffle, and what it followed. Gives whether it followed
    // something, which the rows of the playlists say
    pub(crate) fn create(&self, name: &str, files: &[gio::File]) -> std::io::Result<bool> {
        let name = name.trim();
        if name.is_empty() {
            return Err(invalid_name(name));
        }
        create_in(&self.dir, name, files)?;
        let followed = self.following(name).is_some();
        if followed {
            self.set_following(name, None);
        }
        Ok(followed)
    }

    // Makes a saved playlist of the queue's tracks, `files`, which goes on
    // as the queue would: shuffled like it, to put back the same order,
    // from where it is once it's played, and following what it follows, if
    // anything, see `Following::copied()`. The queue's point is saved first
    pub(crate) fn save_queue_as(&self, name: &str, files: &[gio::File]) -> std::io::Result<()> {
        let name = name.trim();
        self.create(name, files)?;
        copy_unshuffled_in(&self.dir, "", name);
        ResumePoints::update(&self.settings, |points| points.copy("", name));
        if let Some(copied) = self.following("").as_ref().and_then(Following::copied) {
            self.set_following(name, Some(&copied));
        }
        Ok(())
    }

    // Empties a playlist, the selected one, whose tracks the queue no
    // longer has: its file, so that its tracks don't come back at the next
    // start, its order from before a shuffle, and what it followed, see
    // `end_following()`. A saved playlist that's gone isn't written again.
    // Gives what an Undo needs to put it back
    pub(crate) fn empty(&self, name: &str) -> Emptied {
        let no_picks: &[Pick] = &[];
        let written = self.save_queue(name, &[], name.is_empty().then_some(no_picks));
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

    // What the playlists follow, see `Followings`
    pub(crate) fn followings(&self) -> Followings {
        Followings::load(&self.settings)
    }

    // What a playlist follows, empty for the queue
    pub(crate) fn following(&self, name: &str) -> Option<Following> {
        self.followings().get(name)
    }

    // Changes what the playlists follow, and keeps it, unless it's the same
    pub(crate) fn update_followings(&self, change: impl FnOnce(&mut Followings)) {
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
    use crate::resume_point::ResumePoint;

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

    #[test]
    fn a_new_playlist_takes_nothing_a_playlist_of_its_name_left() {
        let store = store();
        // As one deleted outside the app
        filled(&store, "Mix");
        std::fs::remove_file(path_in(&store.dir, "Mix").unwrap()).unwrap();
        assert!(store.create("Mix", &files(&["c"])).unwrap());
        assert_eq!(
            uris(&load_in(&store.dir, "Mix").unwrap()),
            uris(&files(&["c"]))
        );
        assert!(!is_shuffled_in(&store.dir, "Mix"));
        assert_eq!(store.following("Mix"), None);

        // One that took the name since is kept
        let error = store.create("Mix", &[]).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(load_in(&store.dir, "Mix").unwrap().len(), 1);
        // The queue isn't a saved playlist
        assert!(store.create("", &[]).is_err());
        assert!(!store.create("New", &[]).unwrap());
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
