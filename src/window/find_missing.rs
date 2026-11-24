// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

// Find Missing Tracks: looks for the tracks of a playlist whose files are
// gone where they moved in the music folders, first by what the library
// knows of the renamed files, see `library::renamed_to()`, then as an
// imported playlist's are looked for, and among the library's tracks, see
// `playlists::find_moved()`, and puts them back in their places. After
// each scan, the playlists follow the renamed files by themselves, and so
// do the play stats and the favorites, see `follow_renames()`; never by
// the names, which are a guess

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use super::*;
use crate::{cue_sheet, playlists, resume_point::ResumePoints};

// The files renamed since the last scan, see `Window::find_renamed()`
struct Renamed {
    // Their new files, by the URIs they had
    uris: HashMap<String, gio::File>,
    // The playlists whose files have some, and the one selected then
    playlists: Vec<String>,
    selected: String,
}

// How many of a playlist's missing tracks were found
struct Found {
    found: usize,
    missing: usize,
}

impl Window {
    // Runs once no tracks are being read, and counts as a load itself, so
    // that a switch to the playlist, or tracks added to it, wait for it:
    // they would go into the queue or the file meanwhile, and be lost
    // when it's saved
    pub(super) fn find_missing_tracks(&self, name: &str) {
        let name = name.to_string();
        self.after_loads(move |win| {
            if !name.is_empty() && !playlists::exists(&name) {
                return;
            }
            win.set_loading(true);
            glib::spawn_future_local(clone!(
                #[weak]
                win,
                async move {
                    let found = if name == win.selected_playlist() {
                        Some(win.find_missing_in_queue(&name).await)
                    } else {
                        win.find_missing_in_file(&name).await
                    };
                    win.set_loading(false);
                    win.run_after_loads();
                    match found {
                        Some(found) => win.add_toast(found_message(&found)),
                        None => win.add_toast(i18n("Unable to open the playlist")),
                    }
                }
            ));
        });
    }

    // The selected playlist, whose missing tracks are in the queue, where
    // they take the tags of their files in place. Only those whose file
    // wasn't there are looked for; one that can't be read is there. A file
    // can be back since the queue was read, as when its drive is mounted
    // again: it's read where it is, as the Finder would only find it there
    async fn find_missing_in_queue(&self, name: &str) -> Found {
        let queue = self.player().queue();
        let missing: Vec<Track> = queue
            .model()
            .iter::<Track>()
            .flatten()
            .filter(|track| track.missing_reason() == Some(Missing::NotFound))
            .collect();
        if missing.is_empty() {
            return Found {
                found: 0,
                missing: 0,
            };
        }
        let n_missing = missing.len();
        let paths: Vec<PathBuf> = missing
            .iter()
            .filter_map(|track| track.file().path())
            .collect();
        let (back, gone) = gio::spawn_blocking(move || {
            paths
                .into_iter()
                .partition::<Vec<PathBuf>, _>(|path| file_exists(path))
        })
        .await
        .unwrap_or_default();
        let back: HashSet<PathBuf> = back.into_iter().collect();
        let moved = find_moved(gone).await;
        // Still in the queue, as it is now
        let queued: HashSet<Track> = queue.model().iter::<Track>().flatten().collect();
        let found_tracks: Vec<(Track, gio::File)> = missing
            .into_iter()
            .filter(|track| queued.contains(track))
            .filter_map(|track| {
                let path = track.file().path()?;
                let file = if back.contains(&path) {
                    track.file()
                } else {
                    gio::File::for_path(moved.get(&path)?)
                };
                Some((track, file))
            })
            .collect();
        let mut uris = self.update_moved_tracks(found_tracks).await;
        let found = uris.len();
        // Those back where they were keep their places in the files
        uris.retain(|uri, file| file.uri().as_str() != uri.as_str());
        if !uris.is_empty() {
            self.store_queue();
            if let Err(e) = playlists::relocate_unshuffled(name, &uris) {
                log::warn!("Unable to save the order of '{name}' from before it was shuffled: {e}");
            }
            ResumePoints::update(&self.imp().settings, |points| points.relocate(name, &uris));
        }
        Found {
            found,
            missing: n_missing,
        }
    }

    // A playlist that isn't selected, whose tracks are only in its file;
    // the tracks of its preview take the tags of their files in place
    async fn find_missing_in_file(&self, name: &str) -> Option<Found> {
        let missing = {
            let name = name.to_string();
            gio::spawn_blocking(move || Some(missing_paths(&playlists::load(&name)?)))
                .await
                .ok()
                .flatten()?
        };
        let n_missing = missing.len();
        let uris = moved_uris(find_moved(missing).await);
        if !uris.is_empty() {
            // The load this counts as kept appends and switches out since
            // the file was read, so it's read again as it is now
            if let Err(e) = playlists::relocate(name, &uris) {
                log::warn!("Unable to save the playlist '{name}': {e}");
                return None;
            }
            ResumePoints::update(&self.imp().settings, |points| points.relocate(name, &uris));
            self.playlist_saved(name);
            self.shown_playlist_changed(name, &uris).await;
        }
        Some(Found {
            found: uris.len(),
            missing: n_missing,
        })
    }

    // After a scan that changed the library, and after the first of a
    // session, the tracks of the queue and of the saved playlists whose
    // files were renamed or moved into the music folders follow them, and
    // then their play stats and favorites, of those moved within them, see
    // `move_renamed_stats()`, by what the library knows of the files, see
    // `library::renamed_to()`, which is sure, rather than by their names,
    // which Find Missing Tracks guesses by when it's asked: in their files,
    // their orders from before a shuffle, their resume points, and for the
    // selected playlist its tracks in place, as Find Missing Tracks moves
    // them; their kept copies are written again. Without a word. They're
    // looked for in a worker, and only when some were renamed are they
    // moved, once no tracks are read, and counting as a load, as Find
    // Missing Tracks does. One at a time, and again after it if it was
    // asked for meanwhile
    pub(super) fn follow_renames(&self) {
        let imp = self.imp();
        if imp.following_renames.busy() {
            return;
        }
        imp.following_renames.start();
        // Once the queue's tracks are in, as at startup, when they're read
        // after the first scan can end, but looked for outside a load, as
        // the files are looked at one by one, which a slow drive makes long,
        // and most scans move nothing; a load turns the queue's actions off
        // and loses the Undos
        self.after_startup(|win| win.after_loads(Self::look_for_renames));
    }

    fn look_for_renames(&self) {
        glib::spawn_future_local(clone!(
            #[weak(rename_to = win)]
            self,
            async move {
                let Some(renamed) = win.find_renamed().await else {
                    // The stats of files no playlist has
                    win.move_renamed_stats().await;
                    win.end_following_renames();
                    return;
                };
                win.after_loads(move |win| {
                    win.set_loading(true);
                    glib::spawn_future_local(clone!(
                        #[weak]
                        win,
                        async move {
                            win.move_renamed_tracks(renamed).await;
                            win.set_loading(false);
                            win.run_after_loads();
                            // After the tracks: a heart put on since is at
                            // the new URI, and one put on before at the old,
                            // which moves; anything that lands at an old URI
                            // later moves at the next run, as the moves are
                            // worked out from plays.db each time
                            win.move_renamed_stats().await;
                            win.end_following_renames();
                        }
                    ));
                });
            }
        ));
    }

    // The play stats and the favorites of the renamed files follow them, see
    // `play_stats::move_tracks()`, in a worker; then what shows them is told
    async fn move_renamed_stats(&self) {
        let generation = play_stats::history_generation();
        let within = library::music_folder_paths();
        let moved = gio::spawn_blocking(move || {
            let uris = play_stats::stat_uris();
            let moves = library::stat_moves(&uris, &within);
            play_stats::move_tracks(&moves, generation)
        })
        .await;
        match moved {
            Ok(Ok(0)) | Err(_) => (),
            Ok(Ok(moved)) => {
                log::info!("The play stats of {moved} renamed tracks followed them");
                self.favorites_moved();
            }
            Ok(Err(e)) => log::warn!("Unable to move the play stats of the renamed tracks: {e}"),
        }
    }

    fn end_following_renames(&self) {
        let imp = self.imp();
        if imp.following_renames.finish() {
            self.follow_renames();
            return;
        }
        self.library_settled(imp.arrivals_after_renames.take());
    }

    // No scan runs and no renames are followed any more: what waited for
    // the library to settle goes on, the new tracks too when `arrivals`
    // were asked for, see `follow_renames_then_arrivals()`, and the copies
    // of the smart playlists that wait, see `write_smart_copies()`. Each
    // time is counted, for what was picked from the library meanwhile, see
    // `pick_again()`
    pub(super) fn library_settled(&self, arrivals: bool) {
        let settles = &self.imp().library_settles;
        settles.set(settles.get().wrapping_add(1));
        if arrivals {
            self.take_arrivals();
            self.take_playlist_arrivals();
        }
        self.put_waiting_helping();
        self.write_smart_copies(false);
    }

    // Whether a scan or following the renames is changing the library
    pub(super) fn library_settling(&self) -> bool {
        self.library_scanning() || self.imp().following_renames.running()
    }

    // After a scan: the renames are followed before the new tracks are
    // taken in, as a file can be in a playlist under its old path and come
    // in under its new one, which the playlist would then have twice
    pub(super) fn follow_renames_then_arrivals(&self) {
        self.imp().arrivals_after_renames.set(true);
        self.follow_renames();
    }

    // Whether the new tracks wait for the renames being followed, which
    // take them in after, see `end_following_renames()`, for the same
    // reason. Not only after a scan: the queue restored at startup, an Undo
    // or a playlist selected can ask for them in the meantime, and a file
    // renamed as it's tagged into a rule is new to it, see `with_changed()`
    pub(super) fn arrivals_wait_for_renames(&self) -> bool {
        let imp = self.imp();
        let waiting = imp.following_renames.running();
        if waiting {
            imp.arrivals_after_renames.set(true);
        }
        waiting
    }

    // The files of the queue's tracks and of the playlists that were
    // renamed, by the URIs they had, see `library::renamed_to()`, with the
    // playlists whose files have them, and the one whose tracks were in the
    // queue then; none when none was, or the files couldn't be read
    async fn find_renamed(&self) -> Option<Renamed> {
        let selected = self.selected_playlist();
        let queue_paths: Vec<PathBuf> = self
            .player()
            .queue()
            .tracks()
            .iter()
            .filter_map(|track| track.file().path())
            .collect();
        let others: Vec<String> = std::iter::once(String::new())
            .chain(playlists::names())
            .filter(|name| *name != selected)
            .collect();
        let (playlists, moved) = gio::spawn_blocking(move || {
            let mut gone: HashSet<PathBuf> = queue_paths
                .into_iter()
                .filter(|path| !file_exists(path))
                .collect();
            let mut playlists = Vec::new();
            for name in others {
                let Some(files) = playlists::load(&name) else {
                    continue;
                };
                let missing = missing_paths(&files);
                if !missing.is_empty() {
                    gone.extend(missing);
                    playlists.push(name);
                }
            }
            let gone: Vec<PathBuf> = gone.into_iter().collect();
            (playlists, library::renamed_to(&gone))
        })
        .await
        .ok()?;
        if moved.is_empty() {
            return None;
        }
        Some(Renamed {
            uris: moved_uris(moved),
            playlists,
            selected,
        })
    }

    // Moves the tracks that were renamed, once no tracks are read: in the
    // files of the playlists that had them, and of the one that was
    // selected when they were looked for, if another is now; and in the
    // queue, for the one selected now, by the URIs the tracks have now
    async fn move_renamed_tracks(&self, renamed: Renamed) {
        let Renamed {
            uris,
            mut playlists,
            selected: was_selected,
        } = renamed;
        let selected = self.selected_playlist();
        if was_selected != selected && !playlists.contains(&was_selected) {
            playlists.push(was_selected);
        }
        let points = |name: &str, uris: &HashMap<String, gio::File>| {
            if let Err(e) = playlists::relocate_unshuffled(name, uris) {
                log::warn!("Unable to save the order of '{name}' from before it was shuffled: {e}");
            }
            ResumePoints::update(&self.imp().settings, |points| points.relocate(name, uris));
            if !name.is_empty() {
                self.playlist_saved(name);
            }
        };
        for name in playlists.iter().filter(|name| **name != selected) {
            if !playlists::exists(name) && !name.is_empty() {
                continue;
            }
            if let Err(e) = playlists::relocate(name, &uris) {
                log::warn!("Unable to save the playlist '{name}': {e}");
                continue;
            }
            points(name, &uris);
            self.shown_playlist_changed(name, &uris).await;
        }
        let moved_tracks: Vec<(Track, gio::File)> = self
            .player()
            .queue()
            .tracks()
            .into_iter()
            .filter_map(|track| {
                let file = uris.get(&track.uri())?.clone();
                Some((track, file))
            })
            .collect();
        if !moved_tracks.is_empty() {
            let uris = self.update_moved_tracks(moved_tracks).await;
            if !uris.is_empty() {
                self.store_queue();
                points(&selected, &uris);
            }
        }
    }

    // The tracks of the preview of a playlist whose files moved, if it's
    // shown, take the tags of their new files. A read of it going on
    // starts over, as it could have read the old file
    async fn shown_playlist_changed(&self, name: &str, uris: &HashMap<String, gio::File>) {
        if self.reading_preview_of(name, playlists::Kind::Playlist) {
            self.show_playlist_preview(name);
            return;
        }
        if self.shown_playlist().as_deref() != Some(name) {
            return;
        }
        let moved: Vec<(Track, gio::File)> = self
            .imp()
            .album_tracks
            .tracks()
            .into_iter()
            .filter_map(|track| {
                let file = uris.get(&track.uri())?.clone();
                Some((track, file))
            })
            .collect();
        self.update_moved_tracks(moved).await;
    }

    // Reads the new files of tracks that moved, and gives each track the
    // tags of its file, if the file gives one track, as it did before:
    // a file that a CUE sheet splits now stays missing. Returns the URIs
    // the tracks had, with their new files
    async fn update_moved_tracks(
        &self,
        moved: Vec<(Track, gio::File)>,
    ) -> HashMap<String, gio::File> {
        let receiver = load_tracks(moved.iter().map(|(_, file)| file.clone()).collect(), true);
        let mut uris = HashMap::new();
        for (track, file) in moved {
            let Ok(data) = receiver.recv().await else {
                break;
            };
            let Ok([data]) = <[_; 1]>::try_from(data) else {
                continue;
            };
            if data.is_missing() {
                continue;
            }
            uris.insert(track.uri(), file);
            track.update(data);
            self.show_updated_track(&track);
        }
        uris
    }
}

// Whether a track's file is there, or its CUE sheet's for a track of one.
// This blocks
fn file_exists(path: &Path) -> bool {
    cue_sheet::location_exists(path) || path.exists()
}

// The new paths of the files among `paths` that are gone and that the
// library knows were renamed, see `library::renamed_to()`. This blocks
pub(super) fn renamed_paths(paths: &HashSet<PathBuf>) -> HashSet<PathBuf> {
    let gone: Vec<PathBuf> = paths
        .iter()
        .filter(|path| !file_exists(path))
        .cloned()
        .collect();
    if gone.is_empty() {
        return HashSet::new();
    }
    library::renamed_to(&gone).into_values().collect()
}

// Where the files moved, by their old paths, looked for in another thread,
// as the music folders can be on a slow drive: first by the files the
// library knows were renamed, see `library::renamed_to()`, which is sure,
// and then by their names, which is a guess, for the others
async fn find_moved(paths: Vec<PathBuf>) -> HashMap<PathBuf, PathBuf> {
    if paths.is_empty() {
        return HashMap::new();
    }
    let music_folders = library::music_folder_paths();
    gio::spawn_blocking(move || {
        let mut moved = library::renamed_to(&paths);
        let rest: Vec<PathBuf> = paths
            .into_iter()
            .filter(|path| !moved.contains_key(path))
            .collect();
        moved.extend(playlists::find_moved(&rest, &music_folders, || {
            playlists::LibraryIndex::new(library::track_paths())
        }));
        moved
    })
    .await
    .unwrap_or_default()
}

fn found_message(found: &Found) -> String {
    let Found { found, missing } = *found;
    if missing == 0 {
        return i18n("No tracks are missing");
    }
    let n = missing.to_string();
    let found_text = found.to_string();
    if found == missing {
        ni18n_k(
            // Translators: `{n}` must be left unmodified; it is expanded to
            // the number of tracks of a playlist whose files were missing,
            // and that were all found
            "Found the missing track",
            "Found all {n} missing tracks",
            missing as u32,
            &[("n", &n)],
        )
    } else if found == 0 {
        ni18n_k(
            // Translators: `{n}` must be left unmodified; it is expanded to
            // the number of tracks of a playlist whose files are missing
            "The missing track wasn't found in the music folders",
            "None of the {n} missing tracks were found in the music folders",
            missing as u32,
            &[("n", &n)],
        )
    } else {
        ni18n_k(
            // Translators: `{found}` and `{n}` must be left unmodified;
            // they are expanded to the number of tracks found, and to the
            // number of tracks of a playlist whose files were missing
            "Found {found} of {n} missing track",
            "Found {found} of {n} missing tracks",
            missing as u32,
            &[("found", &found_text), ("n", &n)],
        )
    }
}

// The paths of the `files` that aren't there. This blocks
fn missing_paths(files: &[gio::File]) -> Vec<PathBuf> {
    files
        .iter()
        .filter_map(gio::File::path)
        .filter(|path| !file_exists(path))
        .collect()
}

// The files that tracks moved to, by the URIs they had
fn moved_uris(moved: impl IntoIterator<Item = (PathBuf, PathBuf)>) -> HashMap<String, gio::File> {
    moved
        .into_iter()
        .map(|(old, new)| {
            (
                gio::File::for_path(old).uri().to_string(),
                gio::File::for_path(new),
            )
        })
        .collect()
}
