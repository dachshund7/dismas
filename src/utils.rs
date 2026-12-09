// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

mod fs;
mod threads;
mod ui;

use core::cmp::Ordering;
use std::cell::{Cell, RefCell};

pub(crate) use fs::*;
use gtk::{gdk, gio, glib, prelude::*};
use log::{debug, warn};
pub(crate) use threads::*;
pub(crate) use ui::*;

use crate::{
    audio::Track,
    config::APPLICATION_ID,
    i18n::{i18n_k, ni18n_f},
    zoom_row::ZoomRow,
};

// The path of a file outside the sandbox, for the files that came through
// the document portal. It only names the file: inside the sandbox it can't
// be opened
pub(crate) const ATTRIBUTE_HOST_PATH: &str = "xattr::document-portal.host-path";

// Work on the main thread that runs one at a time, and once more after a
// run if it was asked for meanwhile: `busy()` says whether a run is going,
// and asks for another then, `running()` says it without asking, `start()`
// starts one, and `finish()` ends it, saying whether another was asked for
#[derive(Default)]
pub(crate) struct Rerun {
    running: Cell<bool>,
    asked: Cell<bool>,
}

impl Rerun {
    pub(crate) fn busy(&self) -> bool {
        if self.running.get() {
            self.asked.set(true);
        }
        self.running.get()
    }

    pub(crate) fn running(&self) -> bool {
        self.running.get()
    }

    pub(crate) fn start(&self) {
        self.running.set(true);
    }

    pub(crate) fn ask(&self) {
        self.set_asked(true);
    }

    pub(crate) fn set_asked(&self, asked: bool) {
        self.asked.set(asked);
    }

    pub(crate) fn finish(&self) -> bool {
        self.running.set(false);
        self.asked.take()
    }
}

// Work on the main thread that can be asked for again before the answer to
// the last request came, the answers coming in any order, as from the
// threads of GLib's pool: `ask()` numbers a request, and `is_latest()`
// says whether the answer to one is to the last one asked, the only one
// that's taken. By a number rather than by what was asked, as two requests
// for the same can be answered otherwise, when what they read changed
#[derive(Debug, Default)]
pub(crate) struct Latest(Cell<u64>);

impl Latest {
    pub(crate) fn ask(&self) -> u64 {
        let number = self.0.get().wrapping_add(1);
        self.0.set(number);
        number
    }

    pub(crate) fn is_latest(&self, number: u64) -> bool {
        self.0.get() == number
    }
}

// The part of a list that changed, past the items it has in common at its
// start and at its end, which `same(old, new)` compares: where it starts,
// the number of old items removed there, and the number of new ones put in
// their place. A list keeps its place by its items, so replacing only
// those keeps it where it was
pub(crate) fn changed_range(
    old_len: usize,
    new_len: usize,
    same: impl Fn(usize, usize) -> bool,
) -> (usize, usize, usize) {
    let shorter = old_len.min(new_len);
    let start = (0..shorter).take_while(|&i| same(i, i)).count();
    let end = (0..shorter - start)
        .take_while(|&i| same(old_len - 1 - i, new_len - 1 - i))
        .count();
    (start, old_len - start - end, new_len - start - end)
}

// Compares two values in the given direction, with the missing ones last
// either way
pub(crate) fn cmp_present_first<T: Ord>(a: Option<T>, b: Option<T>, descending: bool) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) if descending => b.cmp(&a),
        (Some(a), Some(b)) => a.cmp(&b),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

// A playlist name to put in a sentence, cut short with "…" if it's long,
// e.g. in a title, where it would make several lines
pub(crate) fn short_playlist_name(name: &str) -> String {
    const MAX_CHARS: usize = 30;
    if name.chars().count() <= MAX_CHARS {
        return name.to_string();
    }
    let short: String = name.chars().take(MAX_CHARS - 1).collect();
    format!("{}…", short.trim_end())
}

// A playlist name in a menu, shortened, as a menu is as wide as its
// longest item; underscores in names would be taken for mnemonics
pub(crate) fn playlist_menu_label(name: &str) -> String {
    short_playlist_name(name).replace('_', "__")
}

pub(crate) fn settings_manager() -> gio::Settings {
    // We ship a single schema for both default and development profiles
    let app_id = APPLICATION_ID.trim_end_matches(".Devel");
    gio::Settings::new(app_id)
}

// The texture types, registered as the tests' binary loads, before any
// test runs. GLib runs a class's init holding one lock for all classes,
// and `Track`'s registers `gdk::Texture` as it makes a property of that
// type; a test making the first texture on another thread at the same time
// would hold the type's registration, waiting for that lock to add the
// type's interfaces, and both, and every test making an object of a new
// class after them, would wait forever. In the app, `PlayerState` and the
// window's `CoverPicture` register it on the main thread, before any cover
// is loaded
#[cfg(test)]
#[used]
#[unsafe(link_section = ".init_array")]
static REGISTER_TEXTURE_TYPES: extern "C" fn() = {
    extern "C" fn register() {
        // Its parent class too
        gdk::MemoryTexture::static_type();
    }
    register
};

// Settings for a test, kept in memory, never the user's: the schema in
// `data/` is compiled, once a run, into a folder of the tests' own
#[cfg(test)]
pub(crate) fn test_settings() -> gio::Settings {
    static SCHEMAS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let dir = SCHEMAS.get_or_init(|| {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-schemas-XXXXXX")).unwrap();
        let status = std::process::Command::new("glib-compile-schemas")
            .arg("--targetdir")
            .arg(&dir)
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/data"))
            .status()
            .expect("glib-compile-schemas");
        assert!(status.success());
        dir
    });
    let source = gio::SettingsSchemaSource::from_directory(dir, None, false).unwrap();
    let schema = source
        .lookup(APPLICATION_ID.trim_end_matches(".Devel"), false)
        .unwrap();
    let backend = gio::memory_settings_backend_new();
    // With a main context of their own: GSettings tells of a change on the
    // context it was made in, taking it for a moment from the thread that
    // wrote the setting, and on the default one, a test adding a source to
    // it on another thread at that moment would panic. The tests read the
    // settings back rather than waiting to be told
    glib::MainContext::new()
        .with_thread_default(|| gio::Settings::new_full(&schema, Some(&backend), None))
        .unwrap()
}

// Formats seconds as m:ss, or h:mm:ss from an hour
pub(crate) fn format_duration(seconds: u64) -> String {
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

// How long tracks last, in hours and minutes, e.g. "1 hour 5 minutes",
// rounded up, so that a short track isn't "0 minutes"
pub(crate) fn length_text(seconds: u64) -> String {
    let minutes_total = u32::try_from(seconds.div_ceil(60)).unwrap_or(u32::MAX);
    let (hours, minutes) = (minutes_total / 60, minutes_total % 60);
    let minutes_text = ni18n_f("{} minute", "{} minutes", minutes, &[&minutes.to_string()]);
    if hours == 0 {
        return minutes_text;
    }
    let hours_text = ni18n_f(
        // Translators: the `{}` must be left unmodified; it is expanded to
        // the number of hours that the tracks of a playlist last
        "{} hour",
        "{} hours",
        hours,
        &[&hours.to_string()],
    );
    if minutes == 0 {
        return hours_text;
    }
    i18n_k(
        // Translators: `{hours}` and `{minutes}` must be left unmodified;
        // they are expanded to "1 hour" and "5 minutes" in "1 hour 5
        // minutes", how long the tracks of a playlist last
        "{hours} {minutes}",
        &[("hours", &hours_text), ("minutes", &minutes_text)],
    )
}

// How many tracks there are and how long they last, e.g. "12 tracks · 1
// hour 5 minutes", or the count alone when their length isn't known
pub(crate) fn count_and_length(count: String, seconds: u64) -> String {
    if seconds == 0 {
        return count;
    }
    i18n_k(
        // Translators: `{count}` and `{length}` must be left unmodified;
        // they are expanded to how many tracks a playlist has and how long
        // they last, e.g. "12 tracks" and "1 hour 5 minutes"
        "{count} · {length}",
        &[("count", &count), ("length", &length_text(seconds))],
    )
}

// The time left, with a minus sign. An explicit LRM character keeps the
// minus sign in front of the time in RTL locales, instead of getting flipped
// at the end of the text
pub(crate) fn format_remaining_time(seconds: u64) -> String {
    format!("\u{200e}\u{2212}{}", format_duration(seconds))
}

// A hash in lowercase hex, as it names caches and albums, and has to stay
// the same across versions of the hashing crates
pub(crate) fn hex(hash: &[u8]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}

// A path to show, with the home folder as "~"
pub(crate) fn home_path(path: &std::path::Path) -> String {
    match path.strip_prefix(glib::home_dir()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

// Whether Dismas runs in the Flatpak sandbox, which Flatpak marks with
// this file
pub(crate) fn in_flatpak() -> bool {
    std::path::Path::new("/.flatpak-info").is_file()
}

// Makes a named pipe, which opening as usual would wait on
#[cfg(test)]
pub(crate) fn make_test_pipe(path: &std::path::Path) {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: the path is a C string that lives through the call
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
}

// Runs `f` in another thread, and fails if it hasn't returned within a
// few seconds, so that an open that waits, or work that a crafted file
// makes endless, fails the test rather than stopping the whole run
#[cfg(test)]
pub(crate) fn within_seconds<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    within(5, f)
}

// As `within_seconds`, with a limit of its own, for work that takes
// seconds in a debug build on a slow machine, but minutes when it goes
// wrong
#[cfg(test)]
pub(crate) fn within<T: Send + 'static>(seconds: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || sender.send(f()));
    receiver
        .recv_timeout(std::time::Duration::from_secs(seconds))
        .unwrap_or_else(|_| {
            panic!("it didn't return within {seconds} s, as when it waits on a named pipe")
        })
}

// A WAV file of silence, 8000 bytes a second
#[cfg(test)]
pub(crate) fn write_test_wav(path: &std::path::Path, seconds: u32) {
    let data_size = 8000 * seconds;
    let mut bytes = Vec::new();
    bytes.extend(b"RIFF");
    bytes.extend((36 + data_size).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    // PCM, mono, 8000 Hz, 8000 bytes a second, 1 byte a frame, 8 bits
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(8000u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(8u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend(data_size.to_le_bytes());
    bytes.resize(bytes.len() + data_size as usize, 128);
    std::fs::write(path, bytes).unwrap();
}

// Writes an ID3v2 tag to a test file, as a tagger would, in ID3v2.4 or
// ID3v2.3. It's the only
// code that writes tags: Dismas never writes to music files, which
// clippy.toml enforces
#[cfg(test)]
#[expect(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    reason = "tests need files with tags to read"
)]
pub(crate) fn write_test_id3v2(
    path: &std::path::Path,
    tag: &lofty::id3::v2::Id3v2Tag,
    id3v23: bool,
) {
    use lofty::{config::WriteOptions, tag::TagExt};
    let options = WriteOptions::default().use_id3v23(id3v23);
    tag.save_to_path(path, options).unwrap();
}

// Text from a file without NUL characters, which a tag can hold, and a
// D-Bus string can't: the bus takes such a message as invalid, and ends the
// connection that sent it, so that a single file would cut off the desktop's
// media controls until Dismas is started again
pub(crate) fn without_nul(text: impl Into<String>) -> String {
    let text = text.into();
    if text.contains('\0') {
        text.replace('\0', "")
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    // Something that waits for a run looks at it with `running()`, which
    // mustn't ask for another, as `busy()` does: the new tracks wait for
    // the renames that way, which would otherwise be followed twice
    #[test]
    fn only_busy_asks_for_another_run() {
        let rerun = Rerun::default();
        assert!(!rerun.running() && !rerun.busy());
        rerun.start();
        assert!(rerun.running());
        assert!(!rerun.finish());
        rerun.start();
        assert!(rerun.busy());
        assert!(rerun.finish());
        assert!(!rerun.running());
    }

    // Two requests for the same, the second asked before the first one's
    // answer came, as the album grid searches for the favorite albums when
    // one is marked and then unmarked: whichever answer comes first, only
    // the second one's is taken, until another is asked
    #[test]
    fn only_the_answer_to_the_last_request_is_taken() {
        let latest = Latest::default();
        let first = latest.ask();
        let second = latest.ask();
        assert!(latest.is_latest(second));
        assert!(!latest.is_latest(first));
        let third = latest.ask();
        assert!(!latest.is_latest(second));
        assert!(latest.is_latest(third));
    }

    #[test]
    fn nul_characters_are_taken_out() {
        assert_eq!(without_nul("Die\0 Forelle\0"), "Die Forelle");
        assert_eq!(without_nul("Die Forelle"), "Die Forelle");
    }

    #[test]
    fn every_item_is_worked_on_once_in_threads() {
        let items: Vec<u32> = (0..100).collect();
        let mut seen = vec![0; items.len()];
        super::in_threads(
            &items,
            4,
            |n| n * 2,
            |i, doubled| {
                assert_eq!(doubled, items[i] * 2);
                seen[i] += 1;
                Ok::<_, ()>(())
            },
        )
        .unwrap();
        assert!(seen.iter().all(|&n| n == 1));

        // More threads than items, and no items
        let mut count = 0;
        super::in_threads(
            &items[..2],
            8,
            |n| *n,
            |_, _| {
                count += 1;
                Ok::<_, ()>(())
            },
        )
        .unwrap();
        assert_eq!(count, 2);
        let none: [u32; 0] = [];
        super::in_threads(&none, 4, |n| *n, |_, _| Err("called")).unwrap();
    }

    #[test]
    fn an_error_stops_the_threads() {
        // Each item takes long enough that the threads can't get through
        // them all before the first result is handed over
        let items: Vec<u32> = (0..200).collect();
        let worked = std::sync::atomic::AtomicUsize::new(0);
        let result = super::in_threads(
            &items,
            4,
            |_| {
                std::thread::sleep(std::time::Duration::from_millis(1));
                worked.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            },
            |_, ()| Err("stop"),
        );
        assert_eq!(result, Err("stop"));
        assert!(worked.into_inner() < items.len());
    }

    use super::*;

    #[test]
    fn folders_are_listed_like_a_file_manager_shows_them() {
        let root = std::env::temp_dir().join(format!("dismas-utils-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        // The files right in the folder sort by its own name, "M"
        let base = root.join("M");
        for path in [
            "b.flac",
            "a.flac",
            ".hidden.flac",
            "Disc 10/x.flac",
            "Disc 2/x.flac",
            "Album/track10.flac",
            "Album/track2.flac",
            ".git/x.flac",
        ] {
            let path = base.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }

        let files = load_files_from_folder(&gio::File::for_path(&base), true);
        let names: Vec<String> = files
            .iter()
            .map(|file| {
                let path = file.path().unwrap();
                path.strip_prefix(&base).unwrap().display().to_string()
            })
            .collect();
        assert_eq!(
            names,
            [
                "Album/track2.flac",
                "Album/track10.flac",
                "Disc 2/x.flac",
                "Disc 10/x.flac",
                "a.flac",
                "b.flac",
                ".hidden.flac",
                ".git/x.flac",
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn only_folders_that_are_still_there_can_have_files_left() {
        let error = |code| glib::Error::new(code, "");
        assert!(!may_have_files(&error(gio::IOErrorEnum::NotFound)));
        assert!(!may_have_files(&error(gio::IOErrorEnum::NotDirectory)));
        assert!(may_have_files(&error(gio::IOErrorEnum::PermissionDenied)));
        assert!(may_have_files(&error(gio::IOErrorEnum::TimedOut)));
        assert!(may_have_files(&error(gio::IOErrorEnum::Failed)));
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_read_is_noted() {
        use std::os::unix::fs::PermissionsExt;

        // Root reads any folder, as in the containers of CI
        // SAFETY: geteuid has no preconditions
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = std::env::temp_dir().join(format!("dismas-unread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let locked = root.join("Locked");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(root.join("a.flac"), "").unwrap();
        std::fs::write(locked.join("b.flac"), "").unwrap();

        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let tree = read_folder_tree(&gio::File::for_path(&root), true, &|_| true);
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        let files: Vec<_> = tree.files.iter().filter_map(FileExt::path).collect();
        assert_eq!(files, [root.join("a.flac")]);
        assert_eq!(tree.unread, [locked]);

        // A folder that isn't there has nothing left in it
        let gone = read_folder_tree(&gio::File::for_path(root.join("Gone")), true, &|_| true);
        assert!(gone.unread.is_empty());
        std::fs::remove_dir_all(&root).unwrap();
    }

    // A deep tree is read with no more folders open at once than a few,
    // however deep it goes. Other tests open files meanwhile, so the count
    // has room for them
    #[test]
    fn a_deep_tree_is_read_without_keeping_its_folders_open() {
        let root = std::env::temp_dir().join(format!("dismas-deep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let depth = 400;
        let deepest = (0..depth).fold(root.clone(), |path, _| path.join("d"));
        std::fs::create_dir_all(&deepest).unwrap();
        std::fs::write(deepest.join("a.flac"), "").unwrap();

        let open = || std::fs::read_dir("/proc/self/fd").map_or(0, Iterator::count);
        let before = open();
        let most = std::cell::Cell::new(before);
        let tree = read_folder_tree(&gio::File::for_path(&root), true, &|_| {
            most.set(most.get().max(open()));
            true
        });
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(tree.files.len(), 1);
        assert!(tree.unread.is_empty());
        assert!(
            most.get() < before + depth / 4,
            "{} open",
            most.get() - before
        );
    }

    #[test]
    fn playlists_are_not_audio_but_webm_files_can_be() {
        use std::path::Path;
        for name in ["a.flac", "b.MP3", "c.opus", "d.m4a", "e.mka", "f.webm"] {
            assert!(is_audio_path(Path::new(name)), "{name}");
        }
        for name in [
            "a.m3u", "b.m3u8", "c.pls", "d.asx", "e.wax", "f.wvx", "g.mp4", "h.txt",
        ] {
            assert!(!is_audio_path(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn keeps_short_playlist_names() {
        assert_eq!(short_playlist_name("Mix"), "Mix");
        let name = "a".repeat(30);
        assert_eq!(short_playlist_name(&name), name);
    }

    #[test]
    fn cuts_long_playlist_names() {
        let short = short_playlist_name(&"é".repeat(40));
        assert_eq!(short, format!("{}…", "é".repeat(29)));
        assert_eq!(short.chars().count(), 30);
        // No space before the ellipsis
        let name = format!("{} {}", "a".repeat(28), "b".repeat(10));
        assert_eq!(short_playlist_name(&name), format!("{}…", "a".repeat(28)));
    }

    #[test]
    fn old_files_of_a_cache_are_removed() {
        use std::time::{Duration, SystemTime};

        let dir = std::env::temp_dir().join(format!("dismas-cache-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("folder")).unwrap();
        let old = dir.join("old.peaks");
        let used = dir.join("used.peaks");
        std::fs::write(&old, "").unwrap();
        std::fs::write(&used, "").unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(100 * 24 * 60 * 60);
        for path in [&old, &used] {
            std::fs::File::options()
                .append(true)
                .open(path)
                .unwrap()
                .set_modified(long_ago)
                .unwrap();
        }
        touch(&used);

        remove_old_files(&dir, Duration::from_secs(90 * 24 * 60 * 60));
        assert!(!old.exists());
        assert!(used.exists());
        assert!(dir.join("folder").is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn formats_duration() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(59), "0:59");
        assert_eq!(format_duration(15 * 60), "15:00");
        assert_eq!(format_duration(3600), "1:00:00");
        assert_eq!(format_duration(2 * 3600 - 1), "1:59:59");
        assert_eq!(format_remaining_time(75), "\u{200e}\u{2212}1:15");
    }

    #[test]
    fn only_the_part_of_a_list_that_changed_is_replaced() {
        let range =
            |old: &[u32], new: &[u32]| changed_range(old.len(), new.len(), |o, n| old[o] == new[n]);
        assert_eq!(range(&[1, 2, 3], &[1, 2, 3]), (3, 0, 0));
        assert_eq!(range(&[1, 3], &[1, 2, 3]), (1, 0, 1));
        assert_eq!(range(&[1, 2, 3], &[1, 3]), (1, 1, 0));
        assert_eq!(range(&[1, 2, 3], &[1, 4, 3]), (1, 1, 1));
        assert_eq!(range(&[], &[1, 2]), (0, 0, 2));
        assert_eq!(range(&[1, 2], &[]), (0, 2, 0));
        assert_eq!(range(&[1, 2, 3], &[4, 5]), (0, 3, 2));
        // The items in common at the start and the end don't overlap
        assert_eq!(range(&[1, 1], &[1, 1, 1]), (2, 0, 1));
    }

    #[test]
    fn guarded_falls_back_after_a_panic() {
        assert_eq!(guarded("a file", || 1, || 0), 1);
        assert_eq!(guarded("a file", || panic!("malformed"), || 0), 0);
    }

    #[test]
    fn a_named_pipe_is_turned_down_without_waiting() {
        use std::{io::Read, os::fd::AsRawFd};

        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-test-XXXXXX")).unwrap();
        let pipe = dir.join("cover.jpg");
        make_test_pipe(&pipe);
        let path = pipe.clone();
        let opened = within_seconds(move || open_regular_file(&path).map(drop));
        assert_eq!(opened.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
        // As when the path was swapped for the pipe once it was checked
        let opened = within_seconds(move || open_if_regular(&pipe).map(drop));
        assert_eq!(opened.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);

        // A regular file is read as usual
        let path = dir.join("folder.jpg");
        std::fs::write(&path, "cover").unwrap();
        let mut file = open_regular_file(&path).unwrap();
        // SAFETY: the descriptor is open for the call
        let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
        assert_eq!(flags & libc::O_NONBLOCK, 0);
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "cover");

        // Neither a folder nor a file that isn't there is opened
        assert!(open_regular_file(&dir).is_err());
        let gone = open_regular_file(&dir.join("front.jpg")).unwrap_err();
        assert_eq!(gone.kind(), std::io::ErrorKind::NotFound);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_rename_never_takes_the_place_of_another_file() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-test-XXXXXX")).unwrap();
        let (mix, trip) = (dir.join("Mix.m3u8"), dir.join("Road Trip.m3u8"));
        std::fs::write(&mix, "mix").unwrap();
        std::fs::write(&trip, "trip").unwrap();
        // As where the kernel or the filesystem can't refuse it, too
        for rename in [rename_without_replacing, fs::rename_after_looking] {
            let taken = rename(&mix, &trip).unwrap_err();
            assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read_to_string(&mix).unwrap(), "mix");
            assert_eq!(std::fs::read_to_string(&trip).unwrap(), "trip");
        }
        let road = dir.join("Road.m3u8");
        rename_without_replacing(&mix, &road).unwrap();
        assert_eq!(std::fs::read_to_string(&road).unwrap(), "mix");
        assert!(!mix.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_new_file_never_takes_the_place_of_another() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-test-XXXXXX")).unwrap();
        let mix = dir.join("Mix.m3u8");
        write_without_replacing(&mix, b"mix").unwrap();
        assert_eq!(std::fs::read_to_string(&mix).unwrap(), "mix");

        let taken = write_without_replacing(&mix, b"other").unwrap_err();
        assert_eq!(taken.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&mix).unwrap(), "mix");
        // What was written under another name first is gone both times
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn writes_hashes_as_before() {
        use sha2::{Digest, Sha256};

        assert_eq!(
            hex(&Sha256::digest("abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
