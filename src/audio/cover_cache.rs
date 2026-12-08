// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    collections::HashMap,
    io::Read,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};

use gtk::{gdk, gio, glib, prelude::*};
use log::{debug, warn};
use sha2::{Digest, Sha256};

use crate::{cover_image::CoverImage, cover_theme::CoverTheme, utils};

// The base cover size is 192px, but we need to account for HiDPI;
// better to scale down when rendering on displays with a scaling
// factor of 1 than having to scale up on displays with a scaling
// factor of 2.
const COVER_SIZE: u32 = 192 * 2;

// The cover in the main view is drawn larger than the shared cover
// texture, so it is loaded separately for the current track; we limit its
// size, as the original artwork can be very large, and let the renderer
// scale it down the rest of the way. The cover grows with the window, up
// to about 1000 px in fullscreen, which is 2000 with a scaling factor of 2
const FULL_COVER_SIZE: u32 = 2048;

// The rows of the lists of tracks draw a small copy of the cover, at the
// size of the row's cover with a scaling factor of 2. Drawing the shared
// cover there would have the renderer scale it down with mipmaps in each
// row, which made dragging the scrollbar of a long album stall
const ROW_COVER_SIZE: u32 = 48 * 2;

// Cover files next to the tracks larger than this are not read; covers
// are rarely more than a few megabytes, and this one could be anything
const MAX_COVER_FILE_SIZE: u64 = 32 * 1024 * 1024;

// How long the pictures and the cover files of a track are tried for, as
// each can take the sandbox's whole timeout, and a crafted file can have a
// hundred pictures, which held up the queue and the scan for half an hour;
// a cover decodes in a fraction of a second
const COVER_SEARCH_TIME: Duration = Duration::from_secs(10);

// What the tracks of an album keep of its cover once it's read: the
// thumbnail for the rows, not the larger texture, which only the player
// keeps, for its track (see `CoverReader`)
#[derive(Clone, Debug)]
pub(crate) struct CoverInfo {
    row_texture: gdk::Texture,
    theme: CoverTheme,
    // The file of the track it was read from, which the player's is read
    // from too, see `CoverCache::read_cover()`
    source: PathBuf,
}

impl CoverInfo {
    pub(crate) fn row_texture(&self) -> &gdk::Texture {
        self.row_texture.as_ref()
    }

    // The colors that "Match Cover Art" takes, which are none for a cover
    // that's only grays
    pub(crate) fn theme(&self) -> CoverTheme {
        self.theme
    }
}

// The cover of an album, read once for all its tracks when one of them is
// shown. It's set only when the read was definitive: a cover, or a file
// read fine with none that decodes. A file that couldn't be read leaves it
// unset, to be read again, as a drive that's gone isn't an album without a
// cover. Once set, it doesn't change: a cover that changed gets a slot of
// its own, see `CoverCache::forget()`
#[derive(Debug, Default)]
struct Slot {
    info: OnceLock<Option<CoverInfo>>,
    // Its file for MPRIS, none if it couldn't be written, see
    // `CoverCache::write_file()`
    file: OnceLock<Option<PathBuf>>,
}

type CoverSlot = Arc<Slot>;

// The cover of a track, shared with the other tracks of its album, which
// keep it in memory: it goes once none of them is left
#[derive(Clone, Debug)]
pub(crate) struct AlbumCover {
    slot: CoverSlot,
    uuid: String,
    // Only the cover files of the folder can be the cover, see
    // `album_key()`
    by_folder: bool,
}

impl AlbumCover {
    // The cover, if the album has one and it's read
    pub(crate) fn info(&self) -> Option<&CoverInfo> {
        self.slot.info.get()?.as_ref()
    }

    pub(crate) fn uuid(&self) -> &str {
        &self.uuid
    }

    // Whether the album has a cover, once it's read
    pub(crate) fn known(&self) -> Option<bool> {
        self.slot.info.get().map(Option::is_some)
    }

    // The file of the cover for MPRIS, once it's written
    pub(crate) fn file(&self) -> Option<&Path> {
        self.slot.file.get()?.as_deref()
    }

    // Whether its file for MPRIS was written, or couldn't be
    pub(crate) fn file_tried(&self) -> bool {
        self.slot.file.get().is_some()
    }

    // Whether it's the same slot, which a cover forgotten and read again
    // isn't, though it has the same key
    pub(crate) fn same(&self, other: &AlbumCover) -> bool {
        Arc::ptr_eq(&self.slot, &other.slot)
    }

    // The slot's address, which tells it apart from the others while it's
    // held, as `same()` does
    pub(crate) fn id(&self) -> usize {
        Arc::as_ptr(&self.slot).addr()
    }

    #[cfg(test)]
    pub(crate) fn unread(uuid: &str) -> Self {
        Self {
            slot: CoverSlot::default(),
            uuid: uuid.to_string(),
            by_folder: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn set_read(&self, info: Option<CoverInfo>) {
        let _ = self.slot.info.set(info);
    }
}

// The covers are shared by the tracks of an album, which are loaded in
// separate threads, so the cache is behind a mutex; it's only locked to
// find the slot of a cover, not while loading it
#[derive(Debug)]
pub(crate) struct CoverCache {
    // The albums without a cover are kept as well, so that we don't look
    // for it again for each of their tracks. The tracks hold the slots, so
    // the covers of the albums that are only browsed don't stay in memory
    entries: HashMap<String, Weak<Slot>>,
}

impl CoverCache {
    pub(crate) fn global() -> &'static Mutex<CoverCache> {
        static CACHE: OnceLock<Mutex<CoverCache>> = OnceLock::new();

        CACHE.get_or_init(|| {
            let c = CoverCache::new();
            Mutex::new(c)
        })
    }

    fn new() -> Self {
        CoverCache {
            entries: HashMap::new(),
        }
    }

    // Reads the cover of an album again the next time one of its tracks
    // is read, e.g. after its files changed; the tracks that have the old
    // cover keep it until they're read again
    pub(crate) fn forget(&mut self, uuid: &str) {
        self.entries.remove(uuid);
    }

    fn slot(&mut self, uuid: &str) -> CoverSlot {
        if let Some(slot) = self.entries.get(uuid).and_then(Weak::upgrade) {
            return slot;
        }

        // Forget the covers that no track has anymore
        self.entries.retain(|_, slot| slot.strong_count() > 0);
        let slot = CoverSlot::default();
        self.entries.insert(uuid.to_string(), Arc::downgrade(&slot));
        slot
    }

    // The cover of a track, scaled down to fit in `max_size`: the first of
    // the pictures in its tags and the cover files in its folder that
    // decodes, so that a broken or unsupported one doesn't hide the next
    pub(crate) fn load_cover(
        tag: &lofty::tag::Tag,
        dir: Option<&Path>,
        max_size: u32,
    ) -> Option<CoverImage> {
        use lofty::picture::PictureType;

        let front = tag
            .get_picture_type(PictureType::CoverFront)
            .map(|picture| glib::Bytes::from(picture.data()));
        // If we don't have a CoverFront picture, we fall back to Other
        // and BandLogo types
        let fallbacks = tag
            .pictures()
            .iter()
            .filter(|picture| {
                matches!(
                    picture.pic_type(),
                    PictureType::Other | PictureType::BandLogo
                )
            })
            .map(|picture| glib::Bytes::from(picture.data()));
        // We always favor the cover art in the track metadata because it's going
        // to be in a hot cache; looking for a separate file will blow a bunch of
        // caches out of the water, which will slow down loading the track into the
        // queue model. The files are only read if the pictures don't decode
        let files = dir
            .into_iter()
            .flat_map(Self::cover_files_for)
            .filter_map(|file| read_cover_file(&file));

        let cover = first_within(
            front.into_iter().chain(fallbacks).chain(files),
            COVER_SEARCH_TIME,
            |data| CoverImage::decode(data, max_size),
        );
        if cover.is_none() {
            debug!("No cover art");
        }
        cover
    }

    // The files that can have the cover of the tracks in a folder, in the
    // order they're looked for: the ones named as covers are in it, and
    // then in the folder of the album when it's in a disc folder, as in
    // Album/CD1, which often has no cover of its own. Failing those, the
    // only image in either folder, which can be named after the album
    pub(crate) fn cover_files_for(dir: &Path) -> impl Iterator<Item = PathBuf> {
        Self::cover_files_listed(dir, folder_covers)
    }

    // The same, with the folders listed by `list`, which can keep the
    // listing of an album's folder for each of its disc folders
    pub(crate) fn cover_files_listed(
        dir: &Path,
        mut list: impl FnMut(&Path) -> FolderCovers,
    ) -> impl Iterator<Item = PathBuf> {
        let album = crate::library::disc_album_folder(dir);
        let (named, only) = list(dir);
        let (album_named, album_only) = album.map_or_default(&mut list);
        named
            .into_iter()
            .chain(album_named)
            .chain(only)
            .chain(album_only)
    }

    // The cover files of a folder alone
    #[cfg(test)]
    pub(crate) fn cover_files(dir: &Path) -> impl Iterator<Item = PathBuf> {
        let (named, only) = folder_covers(dir);
        named.into_iter().chain(only)
    }

    // The cover of the album of a track, which its other tracks share,
    // without reading it, which `read_cover()` does when it's shown
    pub(crate) fn cover_key(path: &Path, tag: &lofty::tag::Tag) -> AlbumCover {
        let (uuid, by_folder) = album_key(path, tag);
        let slot = Self::global().lock().unwrap().slot(&uuid);
        AlbumCover {
            slot,
            uuid,
            by_folder,
        }
    }

    // Reads the cover of `cover`'s album from the file of one of its
    // tracks, `path`, and gives it at the size of the player's; its slot is
    // set if it wasn't, with the thumbnail for the rows and the colors. Once
    // it's set, the cover comes from the file it was read from, as the
    // album's tracks can have pictures of their own, which the rows and the
    // colors wouldn't go with; or from `path`, if that file can't be read
    // anymore, as when it was renamed. A file that can't be read gives
    // nothing and leaves the slot unset. This blocks, so it must not be
    // called on the main thread
    pub(crate) fn read_cover(cover: &AlbumCover, path: &Path) -> Option<gdk::Texture> {
        // Known to have none, as a row's read found since the player asked:
        // what's in the file now would be decoded only to be dropped below
        if cover.known() == Some(false) {
            return None;
        }
        if let Some(source) = cover
            .info()
            .map(|info| info.source.as_path())
            .filter(|source| *source != path)
            && let Some(Some(image)) = Self::read_image(cover, source)
        {
            return Some(image.into_texture());
        }
        let image = Self::read_image(cover, path)?;

        if cover.known().is_none() {
            let info = image.as_ref().and_then(|image| {
                debug!("Read the cover art for UUID: {}", cover.uuid);
                // The colors we use for styling the UI, which every cover
                // has, though they're none for a gray one
                let theme = image.theme();
                let row_texture = image.thumbnail(ROW_COVER_SIZE)?.into_texture();
                Some(CoverInfo {
                    row_texture,
                    theme,
                    source: path.to_path_buf(),
                })
            });
            let _ = cover.slot.info.set(info);
        }
        // What the slot says, which another read can have set first
        image
            .filter(|_| cover.known() == Some(true))
            .map(CoverImage::into_texture)
    }

    // The cover in the file of one of the album's tracks, at the size of
    // the player's, if it has one; None if the file can't be read
    fn read_image(cover: &AlbumCover, path: &Path) -> Option<Option<CoverImage>> {
        if cover.by_folder {
            // Only the folder's files can be the cover, but the track's
            // file has to be there, or the folder could be on a drive
            // that's gone
            utils::open_regular_file(path).ok()?;
            let no_tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
            Some(Self::load_cover(&no_tag, path.parent(), COVER_SIZE))
        } else {
            let tags = crate::audio::read_file_tags(path, crate::audio::ReadOptions::COVERS)?;
            Some(Self::load_cover(&tags.tag, path.parent(), COVER_SIZE))
        }
    }

    // Writes the cover of `cover`'s album in `dir` for the MPRIS
    // controller, which can only pass the desktop a file, from the texture
    // the player has of it, unless that was done already. Only the covers
    // the player reads get one: those that the rows read are rarely
    // played, and the file of a photo takes a few hundred KB of the cache,
    // kept for months, see `audio::CACHE_AGE`. A second call for the album
    // waits for the first. This blocks, so it must not be called on the
    // main thread
    pub(crate) fn write_file(cover: &AlbumCover, texture: &gdk::Texture, dir: &Path) {
        cover.slot.file.get_or_init(|| {
            let png = texture.save_to_png_bytes();
            cache_cover_art(dir, &cover.uuid, &png, || {
                Self::global().lock().unwrap().holds(cover)
            })
        });
    }

    // Whether `cover` is its album's slot, rather than one forgotten since,
    // see `forget()`. A forgotten album without a new slot yet has none
    fn holds(&self, cover: &AlbumCover) -> bool {
        self.entries
            .get(&cover.uuid)
            .and_then(Weak::upgrade)
            .is_some_and(|slot| Arc::ptr_eq(&slot, &cover.slot))
    }

    // Loads the cover art of a file again, at full resolution; this does not
    // use the cache, and it blocks, so it must not be called on the main
    // thread
    pub(crate) fn load_full_cover(path: &Path) -> Option<gdk::Texture> {
        let tags = crate::audio::read_file_tags(path, crate::audio::ReadOptions::ALL)?;
        // A file without tags can still have a cover file next to it
        let image = Self::load_cover(&tags.tag, path.parent(), FULL_COVER_SIZE)?;

        Some(image.into_texture())
    }
}

// The key of the cover of a track's album, which its tracks share, and
// whether it's keyed by the track's folder alone, as only the cover files
// in it can be the cover
fn album_key(path: &Path, tag: &lofty::tag::Tag) -> (String, bool) {
    let mut album_artist = None;
    let mut album = None;

    for item in tag.items() {
        match item.key() {
            lofty::prelude::ItemKey::AlbumTitle => album = item.value().text(),
            lofty::prelude::ItemKey::AlbumArtist => album_artist = item.value().text(),
            _ => (),
        }
    }

    // We use the album, its artist and its folder to ensure we share the
    // same cover data for every track in the album; if we don't have an
    // album, we use the file name. Without an album artist, the folder
    // tells albums apart, rather than the artist of each track, which gave
    // each track of a compilation a cover of its own to decode and keep.
    // Without pictures in the tags, the cover can only be a file in the
    // folder, which the tracks in it share, e.g. files without tags. Paths
    // are hashed as bytes, as they are not always valid UTF-8
    let mut hasher = Sha256::new();
    let mut by_folder = false;
    if tag.pictures().is_empty()
        && let Some(parent) = path.parent()
    {
        hasher.update([0]);
        hasher.update(parent.as_os_str().as_encoded_bytes());
        by_folder = true;
    } else if let Some(album) = album {
        hasher.update(album);

        if let Some(artist) = album_artist {
            hasher.update(artist);
        }

        if let Some(parent) = path.parent() {
            hasher.update(parent.as_os_str().as_encoded_bytes());
        }
    } else {
        hasher.update(path.as_os_str().as_encoded_bytes());
    }

    (utils::hex(&hasher.finalize()), by_folder)
}

// What `folder_covers()` finds in a folder
pub(crate) type FolderCovers = (Vec<PathBuf>, Option<PathBuf>);

// The images in a folder that are named as covers, in the order they're
// looked for, and the only image in it, if it has one image and it isn't
// named so. The folder is read, as the case of their names varies, and
// any image type is taken, since glycin goes by the contents; the common
// types come first among files of the same name
pub(crate) fn folder_covers(dir: &Path) -> FolderCovers {
    let mut named: Vec<(u8, u8, PathBuf)> = Vec::new();
    let mut others = Vec::new();
    // The type is guessed from the name, so once for each extension, as
    // a folder has many tracks
    let mut images: HashMap<String, bool> = HashMap::new();
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let (Some(stem), Some(ext)) = (
            path.file_stem().and_then(|s| s.to_str()),
            path.extension().and_then(|s| s.to_str()),
        ) else {
            continue;
        };
        let ext = ext.to_lowercase();
        let ext_rank = match ext.as_str() {
            "jpg" | "jpeg" => 0,
            "png" => 1,
            _ => 2,
        };
        let image = *images.entry(ext).or_insert_with(|| {
            gio::content_type_guess(Some(&path), None)
                .0
                .starts_with("image/")
        });
        if !image {
            continue;
        }
        let stem = stem.to_lowercase();
        let name_rank = match stem.as_str() {
            "cover" => 0,
            "folder" => 1,
            "front" => 2,
            // Windows Media Player's, AlbumArt_{…}_Large.jpg and
            // AlbumArtSmall.jpg
            name if name.starts_with("albumart") && name.ends_with("large") => 3,
            name if name.starts_with("albumart") => 4,
            // A scan of the back cover isn't the cover, even alone
            name if name.starts_with("back") => continue,
            _ => {
                others.push(path);
                continue;
            }
        };
        named.push((name_rank, ext_rank, path));
    }
    named.sort();
    let only = (others.len() == 1).then(|| others.remove(0));
    (named.into_iter().map(|(_, _, path)| path).collect(), only)
}

// The first of the candidates that `decode` makes something of, trying no
// more of them once `limit` has passed
fn first_within<T, U>(
    candidates: impl IntoIterator<Item = T>,
    limit: Duration,
    decode: impl FnMut(T) -> Option<U>,
) -> Option<U> {
    let start = Instant::now();
    candidates
        .into_iter()
        .take_while(|_| start.elapsed() < limit)
        .find_map(decode)
}

// Reads a cover file next to the tracks, unless it's too large
fn read_cover_file(file: &Path) -> Option<glib::Bytes> {
    debug!("Looking for external cover file: {file:?}");

    // Not a named pipe, which would wait for something to write to it
    let opened = utils::open_regular_file(file).ok()?;
    if opened.metadata().ok()?.len() > MAX_COVER_FILE_SIZE {
        warn!("Skipping cover file {file:?}, which is too large");
        return None;
    }
    // The size that procfs and sysfs files report isn't what they hold:
    // /proc/self/pagemap reports 0 and holds hundreds of gigabytes, and a
    // symbolic link among the covers can lead to one, so the read itself
    // stops past the largest size
    let mut data = Vec::new();
    let read = opened.take(MAX_COVER_FILE_SIZE + 1).read_to_end(&mut data);
    match read {
        Ok(_) if data.len() as u64 > MAX_COVER_FILE_SIZE => {
            warn!("Skipping cover file {file:?}, which is too large");
            None
        }
        Ok(_) => Some(glib::Bytes::from_owned(data)),
        Err(e) => {
            warn!("Unable to read cover file {file:?}: {e}");
            None
        }
    }
}

// The folder of the covers saved for MPRIS
#[cfg(not(test))]
pub(crate) fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("dismas").join("covers")
}

// In the tests, a folder of their own for the process, so that a cover read
// in a test is never written among the user's, nor theirs removed
#[cfg(test)]
pub(crate) fn cache_dir() -> PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| glib::mkdtemp(std::env::temp_dir().join("dismas-covers-XXXXXX")).unwrap())
        .clone()
}

// Saves the cover in the cache directory, for the MPRIS controller, see
// `CoverCache::write_file()`
fn cache_cover_art(
    dir: &Path,
    uuid: &str,
    png: &[u8],
    current: impl FnOnce() -> bool,
) -> Option<PathBuf> {
    glib::mkdir_with_parents(dir, 0o700);

    match write_cover_file(dir, uuid, png, current) {
        Ok(path) => Some(path),
        Err(e) => {
            warn!("Unable to cache cover data: {e}");
            None
        }
    }
}

// The cover files are written one at a time, so that a write that removes
// its album's previous files can't remove one written meanwhile for a
// cover read since
static WRITING: Mutex<()> = Mutex::new(());

// Writes a cover to a file named after the album and a hash of the
// picture. A changed cover gets a new file, rather than replacing the old
// one, whose picture the desktop could have kept for the same file name.
// The files of the album's previous covers are removed if `current` says
// the cover is still the album's. The write for a cover read again since,
// as after the album was tagged again, can finish last when its thread
// stalls, and the newer cover's file would be among the ones it removes;
// its own is left to the cleanup of old caches, see `audio::CACHE_AGE`
fn write_cover_file(
    dir: &Path,
    uuid: &str,
    png: &[u8],
    current: impl FnOnce() -> bool,
) -> Result<PathBuf, glib::Error> {
    let hash = utils::hex(&Sha256::digest(png));
    let name = format!("{uuid}-{}.png", &hash[..16]);
    let path = dir.join(&name);
    let _writing = WRITING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if path.exists() {
        // Used, so it's kept when old caches are cleaned up
        utils::touch(&path);
        return Ok(path);
    }

    glib::file_set_contents(&path, png)?;
    debug!("Created cover data cache at {path:?}");
    if !current() {
        debug!("Kept the album's other cover files, as its cover was read again");
        return Ok(path);
    }

    // Along with the file of the album's cover from before the files were
    // named after their picture
    let previous = |file: &str| {
        file != name
            && (file == format!("{uuid}.png")
                || file
                    .strip_prefix(uuid)
                    .is_some_and(|rest| rest.starts_with('-') && rest.ends_with(".png")))
    };
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_name().to_str().is_some_and(previous)
                && let Err(e) = std::fs::remove_file(entry.path())
            {
                warn!("Unable to remove the old cover {:?}: {e}", entry.path());
            }
        }
    }

    Ok(path)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
    };

    use gtk::{gdk, gio, glib, prelude::*};

    use super::{
        AlbumCover, COVER_SIZE, CoverCache, CoverSlot, album_key, first_within, read_cover_file,
        write_cover_file,
    };

    // A crafted file can have a hundred pictures, each taking the whole
    // timeout of the sandbox
    #[test]
    fn covers_are_looked_for_for_a_while_at_most() {
        use std::time::Duration;

        let mut tried = 0;
        let found: Option<u32> = first_within(0..100, Duration::from_millis(30), |_| {
            tried += 1;
            std::thread::sleep(Duration::from_millis(10));
            None
        });
        assert_eq!(found, None);
        assert!(tried < 20, "{tried} tried");
        let first = first_within(0..3, Duration::from_secs(10), |i| (i > 0).then_some(i));
        assert_eq!(first, Some(1));
    }

    #[test]
    fn changed_covers_get_a_new_file() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-covers-XXXXXX")).unwrap();
        let files = || {
            let mut names: Vec<String> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };
        // From before the files were named after their picture, and the
        // cover of another album
        std::fs::write(dir.join("album.png"), b"old").unwrap();
        std::fs::write(dir.join("other-0123456789abcdef.png"), b"other").unwrap();

        let write = |png: &[u8]| write_cover_file(&dir, "album", png, || true).unwrap();
        let first = write(b"first");
        assert_eq!(write(b"first"), first);
        let second = write(b"second");
        assert_ne!(first, second);

        let second_name = second.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(
            files(),
            [second_name, "other-0123456789abcdef.png".to_string()]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cover_files_match_any_case_and_image_type() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-files-XXXXXX")).unwrap();
        for name in [
            "Folder.JPEG",
            "COVER.png",
            "cover.JPG",
            "cover.webp",
            "cover.txt",
            "back.jpg",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }

        let names: Vec<String> = CoverCache::cover_files(&dir)
            .map(|path| path.file_name().unwrap().to_str().unwrap().to_string())
            .collect();
        assert_eq!(
            names,
            ["cover.JPG", "COVER.png", "cover.webp", "Folder.JPEG"]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cover_files_have_other_names_and_places() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-files-XXXXXX")).unwrap();
        let names = |folder: &str| -> Vec<String> {
            CoverCache::cover_files_for(&dir.join(folder))
                .map(|path| {
                    path.strip_prefix(&dir)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect()
        };
        for file in [
            // Windows Media Player's, the large one first
            "WMP/AlbumArtSmall.jpg",
            "WMP/AlbumArt_{0A1B}_Large.jpg",
            "WMP/front.png",
            // The cover of an album whose discs are in their own folders,
            // after their own named covers, and before a lone image
            "Album/cover.jpg",
            "Album/CD1/disc.jpg",
            "Album/CD2/front.jpg",
            // The only image of a folder, unless it's the back cover
            "Named/Abbey Road.jpg",
            "Two/a.jpg",
            "Two/b.jpg",
            "Back/back.jpg",
        ] {
            let path = dir.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }

        assert_eq!(
            names("WMP"),
            [
                "WMP/front.png",
                "WMP/AlbumArt_{0A1B}_Large.jpg",
                "WMP/AlbumArtSmall.jpg"
            ]
        );
        assert_eq!(
            names("Album/CD1"),
            ["Album/cover.jpg", "Album/CD1/disc.jpg"]
        );
        assert_eq!(
            names("Album/CD2"),
            ["Album/CD2/front.jpg", "Album/cover.jpg"]
        );
        assert_eq!(names("Named"), ["Named/Abbey Road.jpg"]);
        assert!(names("Two").is_empty());
        assert!(names("Back").is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn undecodable_cover_files_fall_through() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-files-XXXXXX")).unwrap();
        std::fs::write(dir.join("cover.bmp"), b"not an image").unwrap();
        image::RgbImage::from_pixel(8, 4, image::Rgb([255, 0, 0]))
            .save(dir.join("folder.png"))
            .unwrap();

        let tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
        let cover = CoverCache::load_cover(&tag, Some(&dir), 384).unwrap();
        let texture = cover.into_texture();
        assert_eq!((texture.width(), texture.height()), (8, 4));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn small_cover_files_are_read_whole() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-files-XXXXXX")).unwrap();
        let file = dir.join("cover.jpg");
        std::fs::write(&file, b"a small cover").unwrap();

        let data = read_cover_file(&file).unwrap();
        assert_eq!(&*data, b"a small cover");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // A symbolic link among the covers can lead to a procfs file, which
    // says it's empty and holds hundreds of gigabytes; reading it whole
    // would run out of memory, so the read stops past the largest cover
    #[cfg(target_os = "linux")]
    #[test]
    fn cover_files_are_read_no_further_than_the_largest_size() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-files-XXXXXX")).unwrap();
        let link = dir.join("cover.jpg");
        std::os::unix::fs::symlink("/proc/self/pagemap", &link).unwrap();
        // So the size it gives doesn't keep it from being read
        let metadata = std::fs::metadata(&link).unwrap();
        assert!(metadata.is_file());
        assert_eq!(metadata.len(), 0);

        assert!(read_cover_file(&link).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // A tag with an album, an album artist and a picture, if given
    fn tag(album: Option<&str>, album_artist: Option<&str>, picture: bool) -> lofty::tag::Tag {
        use lofty::{
            picture::{MimeType, Picture, PictureType},
            prelude::{Accessor, ItemKey},
        };

        let mut tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
        if let Some(album) = album {
            tag.set_album(album.to_string());
        }
        if let Some(artist) = album_artist {
            tag.insert_text(ItemKey::AlbumArtist, artist.to_string());
        }
        if picture {
            tag.push_picture(
                Picture::unchecked(b"picture".to_vec())
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Png)
                    .build(),
            );
        }
        tag
    }

    #[test]
    fn the_tracks_of_an_album_share_its_cover() {
        let key = |path: &str, tag: &lofty::tag::Tag| album_key(std::path::Path::new(path), tag);
        let album = tag(Some("Album"), Some("Artist"), true);

        // By album, artist and folder
        assert_eq!(key("/m/A/1.flac", &album), key("/m/A/2.flac", &album));
        assert!(!key("/m/A/1.flac", &album).1);
        assert_ne!(key("/m/A/1.flac", &album), key("/m/B/1.flac", &album));
        let other_artist = tag(Some("Album"), Some("Other"), true);
        assert_ne!(
            key("/m/A/1.flac", &album),
            key("/m/A/2.flac", &other_artist)
        );

        // A compilation without an album artist, whatever each track's artist
        let compilation = tag(Some("Hits"), None, true);
        assert_eq!(
            key("/m/Hits/1.flac", &compilation),
            key("/m/Hits/2.flac", &compilation)
        );

        // Without an album, each file has its own
        let single = tag(None, None, true);
        assert_ne!(key("/m/S/1.flac", &single), key("/m/S/2.flac", &single));

        // Without pictures, by folder alone, as only its cover files can be
        // the cover, whatever the tags
        let bare = tag(Some("Album"), Some("Artist"), false);
        let untagged = tag(None, None, false);
        assert_eq!(key("/m/A/1.flac", &bare), key("/m/A/2.flac", &untagged));
        assert!(key("/m/A/1.flac", &bare).1);
        assert_ne!(key("/m/A/1.flac", &bare), key("/m/A/1.flac", &album));
    }

    // A PNG picture of a size
    pub(crate) fn png(width: u32, height: u32) -> Vec<u8> {
        let mut png = Vec::new();
        image::RgbImage::from_pixel(width, height, image::Rgb([200, 30, 30]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        png
    }

    // A track in `dir`, of the album if given, with the picture if given
    pub(crate) fn wav(
        dir: &Path,
        name: &str,
        album: Option<&str>,
        picture: Option<Vec<u8>>,
    ) -> PathBuf {
        use lofty::{
            picture::{MimeType, Picture, PictureType},
            prelude::Accessor,
        };

        let path = dir.join(name);
        crate::utils::write_test_wav(&path, 1);
        let mut tag = lofty::tag::Tag::new(lofty::tag::TagType::Id3v2);
        tag.set_title(name.to_string());
        if let Some(album) = album {
            tag.set_album(album.to_string());
        }
        if let Some(data) = picture {
            tag.push_picture(
                Picture::unchecked(data)
                    .pic_type(PictureType::CoverFront)
                    .mime_type(MimeType::Png)
                    .build(),
            );
        }
        crate::utils::write_test_id3v2(&path, &tag.into(), false);
        path
    }

    fn key(path: &Path) -> AlbumCover {
        let tags = crate::audio::read_file_tags(path, crate::audio::ReadOptions::ALL).unwrap();
        CoverCache::cover_key(path, &tags.tag)
    }

    fn size(texture: &gdk::Texture) -> (i32, i32) {
        (texture.width(), texture.height())
    }

    #[test]
    fn a_cover_is_read_once_asked_for() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-read-XXXXXX")).unwrap();
        let path = wav(&dir, "1.wav", None, Some(png(8, 4)));

        // Only keyed as the track is read
        let cover = key(&path);
        assert_eq!(cover.known(), None);

        let texture = CoverCache::read_cover(&cover, &path).unwrap();
        assert_eq!(size(&texture), (8, 4));
        assert_eq!(cover.known(), Some(true));
        let info = cover.info().unwrap().clone();
        assert_eq!(size(info.row_texture()), (8, 4));

        // Again for the player, whose texture isn't kept, without changing
        // what the album keeps
        let again = CoverCache::read_cover(&cover, &path).unwrap();
        assert_eq!(size(&again), (8, 4));
        assert_eq!(cover.info().unwrap().row_texture(), info.row_texture());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Most reads are for rows, so a read writes no file for MPRIS: the
    // player has it written, once for the album
    #[test]
    fn the_file_for_mpris_is_written_once_the_player_asks() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-read-XXXXXX")).unwrap();
        let covers = dir.join("covers");
        let path = wav(&dir, "1.wav", None, Some(png(8, 4)));
        let cover = key(&path);
        let texture = CoverCache::read_cover(&cover, &path).unwrap();
        assert!(!covers.exists());
        assert!(!cover.file_tried());

        CoverCache::write_file(&cover, &texture, &covers);
        let file = cover.file().unwrap().to_path_buf();
        assert!(file.starts_with(&covers));
        assert_eq!(image::image_dimensions(&file).unwrap(), (8, 4));

        // Not again
        std::fs::remove_file(&file).unwrap();
        CoverCache::write_file(&cover, &texture, &covers);
        assert!(!file.exists());
        assert_eq!(cover.file(), Some(file.as_path()));

        // Nor once it couldn't be
        let other = AlbumCover::unread("other");
        let blocked = dir.join("blocked");
        std::fs::write(&blocked, b"").unwrap();
        CoverCache::write_file(&other, &texture, &blocked);
        assert!(other.file_tried());
        assert_eq!(other.file(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The write for a cover that was read again since, as after the album
    // was tagged again, can finish last when its thread stalls. It leaves
    // the newer cover's file, which it took for one of the album's previous
    // covers and removed, so that MPRIS had no cover for the newer one's
    // tracks until the end of the session
    #[test]
    fn a_late_write_for_a_cover_read_again_leaves_the_newer_file() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-covers-XXXXXX")).unwrap();
        // A key of the test's own, as the tests share the cache
        let uuid = "a-late-write-for-a-cover-read-again";
        let slot = || AlbumCover {
            slot: CoverCache::global().lock().unwrap().slot(uuid),
            uuid: uuid.to_string(),
            by_folder: false,
        };
        let forget = || CoverCache::global().lock().unwrap().forget(uuid);
        // Of a width each, so that each has a file of its own
        let texture = |width: usize| -> gdk::Texture {
            let bytes = glib::Bytes::from_owned(vec![200; width * 4]);
            gdk::MemoryTexture::new(
                width as i32,
                1,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                width * 4,
            )
            .upcast()
        };

        let old = slot();
        forget();
        let new = slot();
        CoverCache::write_file(&new, &texture(2), &dir);
        CoverCache::write_file(&old, &texture(1), &dir);
        let (old_file, new_file) = (old.file().unwrap(), new.file().unwrap());
        assert_ne!(old_file, new_file);
        assert!(new_file.exists());
        assert!(old_file.exists());

        // The album's cover as it is now still removes the others
        forget();
        let newest = slot();
        CoverCache::write_file(&newest, &texture(3), &dir);
        assert!(newest.file().unwrap().exists());
        assert!(!new_file.exists());
        assert!(!old_file.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // The rows show the thumbnail of the first read, in the colors of its
    // cover, so the player shows its cover too, whichever track it plays,
    // unless that file is gone
    #[test]
    fn an_album_has_the_cover_of_the_file_it_was_first_read_from() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-read-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(4, 8)));
        let cover = key(&first);
        assert!(cover.same(&key(&second)));

        let texture = CoverCache::read_cover(&cover, &first).unwrap();
        assert_eq!(size(&texture), (8, 4));
        let texture = CoverCache::read_cover(&cover, &second).unwrap();
        assert_eq!(size(&texture), (8, 4));

        std::fs::remove_file(&first).unwrap();
        let texture = CoverCache::read_cover(&cover, &second).unwrap();
        assert_eq!(size(&texture), (4, 8));
        assert_eq!(size(cover.info().unwrap().row_texture()), (8, 4));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_file_that_cant_be_read_is_not_an_album_without_a_cover() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-read-XXXXXX")).unwrap();
        let first = wav(&dir, "1.wav", Some("Album"), Some(png(8, 4)));
        let second = wav(&dir, "2.wav", Some("Album"), Some(png(8, 4)));
        let cover = key(&first);
        assert!(cover.same(&key(&second)));

        // As when it was renamed, or its drive is gone
        std::fs::remove_file(&first).unwrap();
        assert!(CoverCache::read_cover(&cover, &first).is_none());
        assert_eq!(cover.known(), None);

        // Read from another track's file
        assert!(CoverCache::read_cover(&cover, &second).is_some());
        assert_eq!(cover.known(), Some(true));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tracks_without_pictures_have_the_cover_of_their_folder() {
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-cover-read-XXXXXX")).unwrap();
        let (with, without) = (dir.join("With"), dir.join("Without"));
        std::fs::create_dir(&with).unwrap();
        std::fs::create_dir(&without).unwrap();
        std::fs::write(with.join("cover.png"), png(6, 6)).unwrap();

        let path = wav(&with, "1.wav", Some("Album"), None);
        let cover = key(&path);
        let texture = CoverCache::read_cover(&cover, &path).unwrap();
        assert_eq!(size(&texture), (6, 6));

        // A folder without one has none, for good
        let path = wav(&without, "1.wav", Some("Album"), None);
        let cover = key(&path);
        assert!(CoverCache::read_cover(&cover, &path).is_none());
        assert_eq!(cover.known(), Some(false));
        std::fs::write(without.join("cover.png"), png(6, 6)).unwrap();
        assert!(CoverCache::read_cover(&cover, &path).is_none());
        assert_eq!(cover.known(), Some(false));

        // Nor is a track that's gone one without
        let gone = wav(&with, "2.wav", Some("Album"), None);
        let cover = key(&gone);
        std::fs::remove_file(&gone).unwrap();
        CoverCache::global().lock().unwrap().forget(cover.uuid());
        let cover = AlbumCover {
            slot: CoverSlot::default(),
            ..cover
        };
        assert!(CoverCache::read_cover(&cover, &gone).is_none());
        assert_eq!(cover.known(), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn covers_go_once_no_track_has_them() {
        let mut cache = CoverCache::new();
        let first = cache.slot("first");
        assert!(Arc::ptr_eq(&first, &cache.slot("first")));

        // The cover is dropped with the last track that had it, and its
        // entry once another cover is looked up
        drop(first);
        let _second = cache.slot("second");
        assert!(!cache.entries.contains_key("first"));
        assert!(cache.entries.contains_key("second"));
    }

    // Prints the colors of the cover of each folder under DISMAS_COVERS_DIR,
    // loaded like the app does, to tune `cover_theme.rs` on real covers
    // rather than on palettes picked by eye:
    //   DISMAS_COVERS_DIR=~/Music cargo test print_palettes -- --ignored --nocapture
    // Each album has a line with its folder, then lines with:
    // - the share of the cover that isn't white, then the groups of those
    //   pixels, merged, with their OKLCH and share of them
    // - the roles: P, the main color, S, the second, and A, the accent
    // - for each color scheme, the window, the glow behind the cover, the
    //   accent and the accent color of text, with the contrast of the text
    //   on the first two (plain / dimmed), of white on the accent, and of
    //   the accent color of text on the glow
    #[test]
    #[ignore]
    fn print_palettes() {
        use crate::cover_theme::{
            Oklch, ResolvedTheme, adwaita_text, blend, clusters_of, contrast_ratio, rgb,
        };

        fn hex(color: &gdk::RGBA) -> String {
            let byte = |c: f32| (c * 255.0).round() as u8;
            format!(
                "#{:02x}{:02x}{:02x}",
                byte(color.red()),
                byte(color.green()),
                byte(color.blue())
            )
        }
        fn lch_hex(color: Option<Oklch>) -> String {
            color.map_or("-".to_string(), |color| hex(&color.rgba(1.0)))
        }
        // The contrast of Adwaita's text on a surface, and of the dimmed text
        fn text(bg: &gdk::RGBA, dark: bool) -> String {
            let (fg, alpha) = adwaita_text(dark);
            let bg = rgb(bg);
            format!(
                "{:.2}/{:.2}",
                contrast_ratio(blend(fg, alpha, bg), bg),
                contrast_ratio(blend(fg, alpha * 0.55, bg), bg)
            )
        }

        let root = std::env::var_os("DISMAS_COVERS_DIR").expect("DISMAS_COVERS_DIR is not set");
        let mut dirs = vec![PathBuf::from(root)];
        let mut albums = 0;
        while let Some(dir) = dirs.pop() {
            let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .collect();
            entries.sort();
            dirs.extend(entries.iter().rev().filter(|path| path.is_dir()).cloned());

            let tags = entries
                .iter()
                .filter(|path| {
                    gio::content_type_guess(Some(path), None)
                        .0
                        .starts_with("audio/")
                })
                .find_map(|path| {
                    crate::audio::read_file_tags(path, crate::audio::ReadOptions::ALL)
                });
            let Some(tags) = tags else {
                continue;
            };
            let Some(image) = CoverCache::load_cover(&tags.tag, Some(&dir), COVER_SIZE) else {
                continue;
            };
            albums += 1;
            println!("{}", dir.display());

            let (mut clusters, coverage) = clusters_of(&image.samples());
            clusters.sort_by(|a, b| b.share.total_cmp(&a.share));
            let groups: Vec<String> = clusters
                .iter()
                .map(|cluster| {
                    let lch = cluster.color.lch();
                    format!(
                        "{} {:.2} {:.3} {:3.0} {:.3}",
                        hex(&lch.rgba(1.0)),
                        lch.l,
                        lch.c,
                        lch.h,
                        cluster.share
                    )
                })
                .collect();
            println!("  groups\t{:.3}\t{}", coverage, groups.join("\t"));

            let theme = image.theme();
            println!(
                "  roles\tP {}\tS {}\tA {}",
                lch_hex(theme.primary),
                lch_hex(theme.secondary),
                lch_hex(theme.accent)
            );
            for dark in [false, true] {
                let resolved = ResolvedTheme::for_scheme(&theme, dark);
                let mut line = vec![if dark { "  dark" } else { "  light" }.to_string()];
                if let Some(surfaces) = &resolved.surfaces {
                    line.push(format!(
                        "base {} {}",
                        hex(&surfaces.base),
                        text(&surfaces.base, dark)
                    ));
                    line.push(format!(
                        "glow {} {}",
                        hex(&surfaces.stage[0]),
                        text(&surfaces.stage[0], dark)
                    ));
                }
                if let Some(accent) = &resolved.accent {
                    line.push(format!(
                        "accent {} {:.2}",
                        hex(&accent.bg),
                        contrast_ratio(rgb(&accent.fg), rgb(&accent.bg))
                    ));
                    let against = resolved.surfaces.map_or_else(
                        || if dark { [0.133; 3] } else { [0.98; 3] },
                        |surfaces| rgb(&surfaces.stage[0]),
                    );
                    line.push(format!(
                        "text {} {:.2}",
                        hex(&accent.standalone),
                        contrast_ratio(rgb(&accent.standalone), against)
                    ));
                }
                println!("{}", line.join("\t"));
            }
        }
        println!("{albums} albums");
    }
}
