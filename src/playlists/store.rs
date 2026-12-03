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
}

#[cfg(test)]
mod tests {
    use super::*;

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
