// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

// Marks a file of a cache as used, so that `remove_old_files()` keeps it
pub(crate) fn touch(path: &std::path::Path) {
    let result = std::fs::File::options()
        .append(true)
        .open(path)
        .and_then(|file| file.set_modified(std::time::SystemTime::now()));
    if let Err(e) = result {
        debug!("Unable to mark {path:?} as used: {e}");
    }
}

// Removes the files of a cache folder that weren't changed or used for
// `age`. The caches of waveforms and covers would otherwise only grow, with
// a file for every track and album ever played; one that's needed again is
// made again
pub(crate) fn remove_old_files(dir: &std::path::Path, age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let old = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|since| since > age);
        if metadata.is_file()
            && old
            && let Err(e) = std::fs::remove_file(entry.path())
        {
            warn!("Unable to remove {:?}: {e}", entry.path());
        }
    }
}

// Removes a file, which can be gone already
pub(crate) fn remove_if_exists(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

// Opens a file that anyone could have put there, such as a cover next to
// the tracks or a track of a playlist, if it's a regular file. Opening a
// named pipe would wait for something to write to it, which stopped the
// queue loader, or a scan, for good. Checking the path first isn't enough,
// as a symbolic link can be swapped for a pipe in between, so the file is
// opened without waiting, and the file opened is checked
pub(crate) fn open_regular_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    // So that a device is never opened, as far as the path tells
    if !std::fs::metadata(path)?.is_file() {
        return Err(not_a_regular_file());
    }
    open_if_regular(path)
}

pub(super) fn open_if_regular(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::{fd::AsRawFd, unix::fs::OpenOptionsExt};

    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(not_a_regular_file());
    }
    // Reading a regular file never waits, but it's read as usual, so that
    // nothing reading it is ever told to try again
    let fd = file.as_raw_fd();
    // SAFETY: the descriptor is open for both calls, which only change its
    // flags
    let cleared = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags != -1 && libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) != -1
    };
    if !cleared {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

// Reads a file that anyone could have put there, opened as
// `open_regular_file()` does, or none when it holds more than `max` bytes.
// The size that procfs and sysfs files report isn't what they hold, so the
// read itself stops past `max`
pub(crate) fn read_up_to(path: &std::path::Path, max: u64) -> std::io::Result<Option<Vec<u8>>> {
    use std::io::Read;

    let mut contents = Vec::new();
    open_regular_file(path)?
        .take(max.saturating_add(1))
        .read_to_end(&mut contents)?;
    Ok((contents.len() as u64 <= max).then_some(contents))
}

fn not_a_regular_file() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file")
}

// Renames a file, but not over another, which fails as `AlreadyExists`: a
// rename takes the place of a file at the new name without a word, and a
// playlist can take the name after it was checked, as from another window
// or a folder kept in sync. Where the kernel or the filesystem
// can't rename without replacing, the new name is looked for just before
#[cfg(target_os = "linux")]
pub(crate) fn rename_without_replacing(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    let (c_from, c_to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both paths are C strings that outlive the call
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            c_from.as_ptr(),
            libc::AT_FDCWD,
            c_to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    // ENOSYS before Linux 3.15, EPERM from a seccomp filter that doesn't
    // know the call, EINVAL from a filesystem that can't
    if matches!(
        error.raw_os_error(),
        Some(libc::ENOSYS | libc::EPERM | libc::EINVAL)
    ) {
        return rename_after_looking(from, to);
    }
    Err(error)
}

#[cfg(target_os = "linux")]
fn c_path(path: &std::path::Path) -> std::io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;

    std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))
}

// Reads a file's status with `statx`, by the system call itself rather
// than libc's wrapper, which older glibcs and musl lack. Where there's no
// such call, as on Linux before 4.11, it fails with ENOSYS, and with EPERM
// from a seccomp filter that doesn't know it, as in some containers
#[cfg(target_os = "linux")]
pub(crate) fn statx(
    path: &std::path::Path,
    flags: libc::c_int,
    mask: libc::c_uint,
) -> std::io::Result<libc::statx> {
    let c_path = c_path(path)?;
    // SAFETY: statx is a C struct of integers, for which zeroes are a value
    let mut buf: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the path is a C string that outlives the call, and the buffer
    // is a statx, which the call fills in
    let result = unsafe {
        libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            c_path.as_ptr(),
            flags,
            mask,
            &raw mut buf,
        )
    };
    if result != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(buf)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn rename_without_replacing(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    rename_after_looking(from, to)
}

pub(super) fn rename_after_looking(
    from: &std::path::Path,
    to: &std::path::Path,
) -> std::io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

// Writes a new file, but not over another, which fails as `AlreadyExists`,
// for the reason `rename_without_replacing()` gives. As GLib writes a file,
// it's written whole under another name first, so that a crash can't leave
// half of it, then renamed. The other name is shaped as GLib's too, the
// file's with a dot and six characters after it, which the names of
// playlists leave room for
pub(crate) fn write_without_replacing(
    path: &std::path::Path,
    contents: &[u8],
) -> std::io::Result<()> {
    use std::io::Write;

    let temporary = temporary_path(path);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = file
        .write_all(contents)
        .and_then(|()| file.sync_all())
        .and_then(|()| rename_without_replacing(&temporary, path));
    if written.is_err() {
        // Nothing more can be done about one that stays
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

fn temporary_path(path: &std::path::Path) -> std::path::PathBuf {
    use rand::RngExt;

    const CHARACTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut rng = rand::rng();
    let mut name = path.as_os_str().to_os_string();
    name.push(".");
    for _ in 0..6 {
        let character = CHARACTERS[rng.random_range(0..CHARACTERS.len())];
        name.push(char::from(character).to_string());
    }
    name.into()
}

// Whether a file is an audio track, guessing from its name only, which is
// much faster than looking at its contents when scanning a whole library
pub(crate) fn is_audio_path(path: &std::path::Path) -> bool {
    let (mime_type, _) = gio::content_type_guess(Some(path), None);
    is_audio_type(&mime_type)
}

// Playlists have audio types too. WebM files have a video type, but are
// nearly always downloaded music in the music folders, with a video or
// not, and only their sound is played
pub(crate) fn is_audio_type(mime_type: &str) -> bool {
    const PLAYLISTS: [&str; 4] = [
        "audio/x-mpegurl",
        "audio/mpegurl",
        "audio/x-scpls",
        "audio/x-ms-asx",
    ];
    (mime_type.starts_with("audio/") && !PLAYLISTS.contains(&mime_type))
        || mime_type == "video/webm"
}

// What a walk through a folder found
#[derive(Default)]
pub(crate) struct FolderTree {
    // In the order a file manager shows them
    pub(crate) files: Vec<gio::File>,
    // The folders read, the first one included, in no order
    pub(crate) folders: Vec<gio::File>,
    // The symbolic links to folders that were followed
    pub(crate) links: Vec<gio::File>,
    // Whether a symbolic link leads nowhere, as one to a drive that isn't
    // mounted does
    pub(crate) broken_links: bool,
    // The folders that couldn't be read whole, e.g. on a network share that
    // stopped answering: the files in them that weren't found can still be
    // there. Not those that are gone, or aren't folders anymore
    pub(crate) unread: Vec<std::path::PathBuf>,
}

// Following symbolic links, the type is that of what they lead to
const WALK_ATTRIBUTES: &str = "standard::name,standard::type,standard::is-symlink,\
                               unix::device,unix::inode";

struct FolderWalk<'a> {
    recursive: bool,
    keep: &'a dyn Fn(&std::path::Path) -> bool,
    // The device and inode of the folders and files read, which are the
    // same however they're reached
    read: std::collections::HashSet<(u32, u64)>,
    // The links found, with the tree they were found in, which are
    // followed once the folders are read
    links: Vec<(usize, gio::File, gio::FileInfo)>,
    // One for each folder walked, and the one being read
    trees: Vec<FolderTree>,
    current: usize,
}

impl FolderWalk<'_> {
    // The folder's children are gathered, and the folder closed, before
    // any of them is read: a tree of a thousand levels would otherwise keep
    // as many folders open, and every other file the process opens would
    // fail meanwhile, once that's as many as it may have open
    fn tree(&mut self) -> &mut FolderTree {
        &mut self.trees[self.current]
    }

    fn read_folder(&mut self, folder: &gio::File) {
        self.tree().folders.push(folder.clone());
        let mut enumerator = match folder.enumerate_children(
            WALK_ATTRIBUTES,
            gio::FileQueryInfoFlags::NONE,
            None::<&gio::Cancellable>,
        ) {
            Ok(enumerator) => enumerator,
            Err(e) => {
                warn!("Unable to enumerate {}: {e}", folder.uri());
                self.unread(folder, &e);
                return;
            }
        };
        let mut children = Vec::new();
        loop {
            match enumerator.next() {
                Some(Ok(info)) => children.push((enumerator.child(&info), info)),
                Some(Err(e)) => {
                    warn!("Unable to read the whole of {}: {e}", folder.uri());
                    self.unread(folder, &e);
                    break;
                }
                None => break,
            }
        }
        if let (_, Some(e)) = enumerator.close(None::<&gio::Cancellable>) {
            warn!("Unable to close {}: {e}", folder.uri());
        }
        drop(enumerator);
        for (child, info) in children {
            if child.path().is_some_and(|path| !(self.keep)(&path)) {
                continue;
            }
            if info.is_symlink() {
                self.links.push((self.current, child, info));
            } else {
                self.add(child, &info, false);
            }
        }
    }

    fn unread(&mut self, folder: &gio::File, error: &glib::Error) {
        if may_have_files(error)
            && let Some(path) = folder.path()
        {
            self.tree().unread.push(path);
        }
    }

    // A folder is read once, so a link can't make a loop; a file a link
    // leads to is only kept if it wasn't read already, but the files
    // themselves are all kept, as hard links to one file can be meant
    fn add(&mut self, file: gio::File, info: &gio::FileInfo, linked: bool) {
        match info.file_type() {
            gio::FileType::Directory if self.recursive => {
                if self.first_read(info) {
                    if linked {
                        self.tree().links.push(file.clone());
                    }
                    self.read_folder(&file);
                }
            }
            gio::FileType::Regular => {
                if self.first_read(info) || !linked {
                    self.tree().files.push(file);
                }
            }
            // A link that leads nowhere keeps its own type
            gio::FileType::SymbolicLink => self.tree().broken_links = true,
            _ => (),
        }
    }

    // Files that aren't local have no inode, and can't be told apart
    fn first_read(&mut self, info: &gio::FileInfo) -> bool {
        let inode = info.attribute_uint64(gio::FILE_ATTRIBUTE_UNIX_INODE);
        inode == 0
            || self.read.insert((
                info.attribute_uint32(gio::FILE_ATTRIBUTE_UNIX_DEVICE),
                inode,
            ))
    }
}

// Whether a folder that gave `error` while it was read can still have
// files: unless it isn't there anymore, or isn't a folder
pub(super) fn may_have_files(error: &glib::Error) -> bool {
    !error.matches(gio::IOErrorEnum::NotFound) && !error.matches(gio::IOErrorEnum::NotDirectory)
}

// The files and folders in a folder, without the ones whose paths `keep`
// turns down. Symbolic links are followed once the folders without them
// are read, so that one leading back into the folder adds nothing: each
// round follows the links found the round before, in the order of their
// paths, so that of two links to one folder, the same one is read at
// each scan, and with several folders, in the order of the folders
pub(crate) fn read_folder_tree(
    folder: &gio::File,
    recursive: bool,
    keep: &dyn Fn(&std::path::Path) -> bool,
) -> FolderTree {
    read_folder_trees(std::slice::from_ref(folder), recursive, keep, &[])
        .pop()
        .unwrap_or_default()
}

// The same for several folders, a tree for each, in which no folder is
// read twice: the folders without links of all of them are read before
// any link is followed, so that a folder that one holds, and a link in
// another leads to, is read in the one that holds it, by its own path.
// The folders `left_out` aren't read through a link either, as they are
// by their own paths, which `keep` turns down
pub(crate) fn read_folder_trees(
    folders: &[gio::File],
    recursive: bool,
    keep: &dyn Fn(&std::path::Path) -> bool,
    left_out: &[gio::File],
) -> Vec<FolderTree> {
    let mut walk = FolderWalk {
        recursive,
        keep,
        read: std::collections::HashSet::new(),
        links: Vec::new(),
        trees: folders.iter().map(|_| FolderTree::default()).collect(),
        current: 0,
    };
    let info = |folder: &gio::File, flags| {
        folder
            .query_info(WALK_ATTRIBUTES, flags, None::<&gio::Cancellable>)
            .ok()
    };
    // A folder left out that is itself a link leaves its folder to be read
    // where it is
    for folder in left_out {
        if let Some(info) = info(folder, gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS)
            && info.file_type() == gio::FileType::Directory
        {
            walk.first_read(&info);
        }
    }
    for (i, folder) in folders.iter().enumerate() {
        walk.current = i;
        if info(folder, gio::FileQueryInfoFlags::NONE).is_none_or(|info| walk.first_read(&info)) {
            walk.read_folder(folder);
        }
    }
    while !walk.links.is_empty() {
        let mut links = std::mem::take(&mut walk.links);
        links.sort_by_cached_key(|(tree, file, _)| (*tree, file.path()));
        for (tree, file, info) in links {
            walk.current = tree;
            walk.add(file, &info, true);
        }
    }
    // gio::FileEnumerator has no guaranteed order. The files are sorted
    // once, with the keys made once for each file: a library of thousands
    // of files was sorted again at each level of its folders, with the keys
    // made again at each comparison
    for (folder, tree) in folders.iter().zip(&mut walk.trees) {
        tree.files
            .sort_by_cached_key(|file| file_sort_key(Some(folder), file));
    }
    walk.trees
}

// What files are sorted by, in the order a file manager shows them: the
// folder they're in, relative to the base folder, then their name
fn file_sort_key(
    base: Option<&gio::File>,
    file: &gio::File,
) -> (
    (bool, glib::FilenameCollationKey),
    (bool, glib::FilenameCollationKey),
) {
    (
        file_name_key(&folder_sort_name(base, file)),
        file_name_key(&file_sort_name(file)),
    )
}

// The folder of the file, relative to the base folder if it's inside it,
// or else by its own name
fn folder_sort_name(base: Option<&gio::File>, file: &gio::File) -> String {
    let Some(parent) = file.parent() else {
        return String::new();
    };
    base.and_then(|base| base.relative_path(&parent))
        .or_else(|| parent.basename())
        .map_or_default(|path| path.to_string_lossy().into_owned())
}

// Files that aren't paths, like some GVFS locations, have no basename
fn file_sort_name(file: &gio::File) -> String {
    file.basename().map_or_else(
        || file.uri().to_string(),
        |path| path.to_string_lossy().into_owned(),
    )
}

pub(crate) fn cmp_file_names(filename_a: &str, filename_b: &str) -> Ordering {
    file_name_key(filename_a).cmp(&file_name_key(filename_b))
}

// The key a name sorts by: the names starting with "." or "#" go last, and
// the others in the order of file names in the locale, with numbers in
// their order, e.g. "Disc 2" before "Disc 10"
pub(crate) fn file_name_key(name: &str) -> (bool, glib::FilenameCollationKey) {
    (
        name.starts_with(['.', '#']),
        glib::FilenameCollationKey::from(name),
    )
}

#[cfg(test)]
pub(crate) fn load_files_from_folder(folder: &gio::File, recursive: bool) -> Vec<gio::File> {
    load_files_from_folder_filtered(folder, recursive, &|_| true)
}

// The files of a folder, without the files and folders whose paths `keep`
// turns down
pub(crate) fn load_files_from_folder_filtered(
    folder: &gio::File,
    recursive: bool,
    keep: &dyn Fn(&std::path::Path) -> bool,
) -> Vec<gio::File> {
    use std::time::Instant;

    let now = Instant::now();
    let res = read_folder_tree(folder, recursive, keep).files;
    debug!(
        "Folder enumeration: {} us (recursive: {}), total files: {}",
        now.elapsed().as_micros(),
        recursive,
        res.len()
    );

    res
}
