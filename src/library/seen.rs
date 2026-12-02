// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The files the library has had
//!
//! The tracks are made again for each version of the schema, and forgotten
//! when their file goes, but the library also keeps a row for each file it
//! has read, which outlives both. With it, the scan knows a file it has had,
//! at its own path or at another one, by its inode and creation time: a file
//! renamed by a tagger, a CUE sheet taken away, a folder left out and read
//! again, the files of a drive that's back, a file put back from the trash.
//! Such a file keeps the time it was added, and isn't new to the library.
//! A file that is new takes the next arrival number, so that the files that
//! came in after a given moment can be told, for a smart playlist that the
//! queue follows: it takes in the new files that match its rule, but must
//! not take back a track removed by hand when its file is only renamed.

use rusqlite::Statement;

use super::*;

const NANOSECONDS: i64 = 1_000_000_000;

// The rows of files with one inode number that are compared, at most: a
// filesystem that gave many files the same number would tell them apart by
// nothing, and the scan would slow down with each new file
const MAX_SAME_INODE: usize = 64;

// The arrival number of a file new to the library whose tags couldn't be
// read yet, as one that was still being copied: it takes a number once
// they can be. Not NULL, which is the number of a file that never had one,
// as it was there at the first scan of the database
pub(super) const WAITING: i64 = -1;

// What tells a file apart from the others: its inode number, with its
// creation time, as the number of a file that's deleted is given to
// another. The device isn't part of it, as a drive can have another number
// each time it's mounted. FAT and exFAT make the inode numbers up at each
// mount, so there a new file can be taken for one the library had, though
// only when their times match too. The times are in nanoseconds
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Identity {
    pub(super) inode: u64,
    pub(super) created: Option<i64>,
    pub(super) mtime: i64,
    pub(super) size: i64,
}

impl Identity {
    // Whether two are the same file: the same inode, and the same creation
    // time, or else, where either has none, as on most network shares, the
    // same size and modification time, which a file that's renamed keeps.
    // An inode number of 0 tells nothing, as for the files that aren't
    // local, see `first_read()` in `utils/fs.rs`
    pub(super) fn is_same_file(&self, other: &Self) -> bool {
        self.inode != 0
            && self.inode == other.inode
            && match (self.created, other.created) {
                (Some(created), Some(other_created)) => created == other_created,
                _ => self.size == other.size && self.mtime == other.mtime,
            }
    }

    // The inode as the library keeps it: its bits, as SQLite's integers
    // have a sign, so that one with the highest bit set, as some file
    // systems give, is kept as a negative number
    pub(super) fn kept_inode(&self) -> i64 {
        self.inode.cast_signed()
    }

    // What a rename lookup compares, see `query_renamed_to()`
    pub(super) fn kept_identity(&self) -> Option<(i64, i64)> {
        Some((self.kept_inode(), self.created?))
    }

    // When it was last modified, in seconds
    pub(super) fn mtime_seconds(&self) -> i64 {
        self.mtime.div_euclid(NANOSECONDS).max(0)
    }

    // When it was created, in seconds, or else when it was last modified,
    // which is when a file was created on a filesystem that doesn't keep
    // the creation time, unless it was written to since
    pub(super) fn created_seconds(&self) -> i64 {
        self.created
            .filter(|created| *created >= 0)
            .map_or_else(|| self.mtime_seconds(), |created| created / NANOSECONDS)
    }
}

// The filesystems whose inode numbers last, by the type that `statfs`
// gives: a file renamed there keeps its number, and no other file can have
// it while that one is there. FAT and exFAT make the numbers up at each
// mount, network shares can, and the document portal's files are FUSE's
const LASTING_INODES: [u32; 6] = [
    // ext2, ext3 and ext4
    0xEF53,
    // Btrfs
    0x9123_683E,
    // XFS
    0x5846_5342,
    // F2FS
    0xF2F5_2010,
    // bcachefs
    0xCA45_1A4E,
    // ZFS
    0x2FC1_2FC1,
];

// Whether the inode numbers of the filesystem `path` is on last, see
// `LASTING_INODES`
#[cfg(target_os = "linux")]
fn inodes_last(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;

    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: statfs is a C struct of integers, for which zeroes are a value
    let mut buf: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: the path is a C string that outlives the call, and the buffer
    // is a statfs, which the call fills in
    if unsafe { libc::statfs(c_path.as_ptr(), &raw mut buf) } != 0 {
        return false;
    }
    // The type is a long on some architectures and an int on others, and
    // the magic numbers fit in 32 bits
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let kind = buf.f_type as u32;
    LASTING_INODES.contains(&kind)
}

#[cfg(not(target_os = "linux"))]
fn inodes_last(_path: &Path) -> bool {
    false
}

// Where the files of the tracks at `paths` went, by the old paths, for the
// tracks whose files are gone and were renamed or moved into the music
// folders: the file of a single track the library has now has the same
// inode number and creation time as the gone one had, both known, and
// still has them, on a filesystem whose numbers last, see
// `LASTING_INODES`. Not by the size and the times, as
// `Identity::is_same_file()` goes on to, which another file could have. A
// track of a CUE sheet goes by its sheet, and maps to the track with its
// number under the sheet's new path; either way the new path is one of the
// library's tracks, so a file that now has a sheet in its tags, whose
// tracks are under it, isn't taken for it. None when the library can't be
// read. This blocks.
//
// The old path needn't be in a music folder now, as after the music
// folder was moved whole and the setting changed with it, or a folder
// taken out whose files were moved into another. The library's row at it
// is from when it was last scanned, and another file can have been there
// since, played through Open, whose play stats would then be added to
// the renamed file's, and a playlist would get the renamed file in place
// of a track it had lost anyway. The identity is still the renamed
// file's: what isn't sure is only that all that was kept by the old path
// was its own, which it isn't inside the music folders either, for a file
// replaced and played between two scans. Left under paths that no file
// has, the stats would show nowhere, and mix with another file's if one
// came to them again.
//
// A copy that keeps the inode number and the creation time, as a Btrfs or
// LVM snapshot or a ZFS clone does, is taken for the file when it's the
// only other one in the music folders and the file is deleted: the
// playlists and the play stats go to the copy. The device isn't kept, as
// a drive can have another number each time it's mounted, see `Identity`;
// comparing the copy's with that of the gone file's folder would tell it
// apart, but a file would no longer be followed out of a mount point or a
// subvolume that was renamed. It's left so: a snapshot in a hidden
// folder, as Snapper's `.snapshots` and ZFS's `.zfs`, is never scanned;
// two copies give `Lookup::Several`, which moves nothing; and the copy
// holds the same music, whose stats are added to its own, with the moves
// kept in plays.db's journal
pub(crate) fn renamed_to(paths: &[PathBuf]) -> HashMap<PathBuf, PathBuf> {
    with_connection(|conn| rename_lookups(conn, paths)).map_or_else(
        |e| {
            warn!("Unable to look up the renamed files: {e}");
            HashMap::new()
        },
        |lookups| {
            lookups
                .into_iter()
                .filter_map(|(path, lookup)| match lookup {
                    Lookup::Moved(new) => Some((path, new)),
                    _ => None,
                })
                .collect()
        },
    )
}

// What the lookup of a gone path found, see `renamed_to()`, with why it
// found nothing, which the tests and `print_moves` say
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Lookup {
    Moved(PathBuf),
    // The library has no row at its path, or one without an inode number
    // and a creation time past 0
    NeverSeen,
    NoIdentity,
    // No track's file has its identity, or several do
    NoneHasIt,
    Several(Vec<PathBuf>),
    // Its sheet's track of its number isn't one of the library's, or the
    // file now has a sheet in its tags, whose tracks are under it
    NoTrack(PathBuf),
    // The old file is still there
    StillThere,
    // The new file has another identity now, or isn't there
    TargetChanged(PathBuf),
    // On a filesystem whose numbers don't last, see `LASTING_INODES`
    NotLasting(PathBuf),
}

// The lookups of `paths`, as `renamed_to()` makes them, through `conn`,
// which can be a copy of the library's opened as it is. This blocks
pub(crate) fn rename_lookups(
    conn: &Connection,
    paths: &[PathBuf],
) -> rusqlite::Result<Vec<(PathBuf, Lookup)>> {
    #[cfg(test)]
    if let Some(identities) = TEST_IDENTITIES.with_borrow(Clone::clone) {
        let identity = |path: &Path| identities.get(path).copied();
        return query_renamed_to(conn, paths, &identity, &|_: &Path| true);
    }
    let identity = |path: &Path| file_status(path).ok()?.identity.kept_identity();
    query_renamed_to(conn, paths, &identity, &inodes_last)
}

// The new paths of the files of `paths` that were renamed, as
// `renamed_to()` finds them, through `conn`. This blocks
pub(super) fn renamed_paths(
    conn: &Connection,
    paths: &[PathBuf],
) -> rusqlite::Result<HashSet<PathBuf>> {
    Ok(rename_lookups(conn, paths)?
        .into_iter()
        .filter_map(|(_, lookup)| match lookup {
            Lookup::Moved(new) => Some(new),
            _ => None,
        })
        .collect())
}

// In place of the files' inode numbers and creation times, by their paths,
// on a filesystem whose numbers last, for a test of what a rename changes:
// a test's files are on tmpfs, whose numbers don't. None, the files' own
#[cfg(test)]
thread_local! {
    pub(super) static TEST_IDENTITIES: RefCell<Option<HashMap<PathBuf, (i64, i64)>>> =
        RefCell::default();
}

// The same, with `identity` giving a file's inode number and creation time
// now, and `lasting` whether its filesystem's numbers last. The lookups in
// the library come first, as a playlist and plays.db can keep many paths
// that are gone for good, and looking at a file can be slow on a drive
// that's away
pub(super) fn query_renamed_to(
    conn: &Connection,
    paths: &[PathBuf],
    identity: &dyn Fn(&Path) -> Option<(i64, i64)>,
    lasting: &dyn Fn(&Path) -> bool,
) -> rusqlite::Result<Vec<(PathBuf, Lookup)>> {
    let mut row_at = conn.prepare("SELECT inode, created FROM seen_files WHERE path = ?1")?;
    let mut same = conn.prepare(
        "SELECT s.path FROM seen_files s
         WHERE s.inode = ?1 AND s.created = ?2 AND s.path != ?3
             AND EXISTS (SELECT 1 FROM tracks t WHERE t.file = s.path)
         LIMIT 2",
    )?;
    let mut track_at = conn.prepare("SELECT EXISTS (SELECT 1 FROM tracks WHERE path = ?1)")?;
    let mut lookups = Vec::new();
    for path in paths {
        let (file, number) = match cue_sheet::missing_location_parts(path) {
            Some((sheet, number)) => (sheet, Some(number)),
            None => (path.as_path(), None),
        };
        let row = row_at
            .query_row([path_bytes(file)], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?))
            })
            .optional()?;
        let lookup = match row {
            None => Lookup::NeverSeen,
            Some((Some(inode), Some(created))) if inode != 0 && created > 0 => {
                let mut found: Vec<PathBuf> = same
                    .query_map(params![inode, created, path_bytes(file)], |row| {
                        Ok(path_from_bytes(row.get(0)?))
                    })?
                    .collect::<rusqlite::Result<_>>()?;
                match found.len() {
                    0 => Lookup::NoneHasIt,
                    1 => {
                        let new_file = found.remove(0);
                        let new_path = match number {
                            Some(number) => cue_sheet::track_location(&new_file, number),
                            None => new_file.clone(),
                        };
                        if !track_at
                            .query_row([path_bytes(&new_path)], |row| row.get::<_, bool>(0))?
                        {
                            Lookup::NoTrack(new_path)
                        } else if file.exists() {
                            Lookup::StillThere
                        } else if identity(&new_file) != Some((inode, created)) {
                            Lookup::TargetChanged(new_path)
                        } else if !lasting(&new_file) {
                            Lookup::NotLasting(new_path)
                        } else {
                            Lookup::Moved(new_path)
                        }
                    }
                    _ => Lookup::Several(found),
                }
            }
            Some(_) => Lookup::NoIdentity,
        };
        lookups.push((path.clone(), lookup));
    }
    Ok(lookups)
}

// What the scan reads of a file
pub(super) struct FileStatus {
    pub(super) identity: Identity,
    // When the file last changed, in nanoseconds: unlike the modification
    // time, taggers can't keep it from changing when they write the tags,
    // as some do to keep the files in the order they were added
    pub(super) changed: i64,
}

// Reads a file's status, following symbolic links, with `statx`, which
// gives the creation time: Rust's std only calls it with glibc, so with
// musl `Metadata::created()` always fails. Where there's no such call, as
// on Linux before 4.11 or in some containers, it's read as std reads it
#[cfg(target_os = "linux")]
pub(super) fn file_status(path: &Path) -> std::io::Result<FileStatus> {
    use std::os::unix::ffi::OsStrExt;

    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
    // SAFETY: statx is a C struct of integers, for which zeroes are a value
    let mut buf: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: the path is a C string that outlives the call, and the buffer
    // is a statx, which the call fills in
    let result = unsafe {
        libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            c_path.as_ptr(),
            libc::AT_STATX_SYNC_AS_STAT,
            libc::STATX_BASIC_STATS | libc::STATX_BTIME,
            &raw mut buf,
        )
    };
    if result != 0 {
        let error = std::io::Error::last_os_error();
        if matches!(error.raw_os_error(), Some(libc::ENOSYS | libc::EPERM)) {
            return status_of_metadata(path);
        }
        return Err(error);
    }
    let nanoseconds = |time: libc::statx_timestamp| {
        time.tv_sec
            .saturating_mul(NANOSECONDS)
            .saturating_add(i64::from(time.tv_nsec))
    };
    let has = |field| buf.stx_mask & field != 0;
    Ok(FileStatus {
        identity: Identity {
            inode: if has(libc::STATX_INO) { buf.stx_ino } else { 0 },
            created: has(libc::STATX_BTIME).then(|| nanoseconds(buf.stx_btime)),
            mtime: nanoseconds(buf.stx_mtime),
            size: i64::try_from(buf.stx_size).unwrap_or(i64::MAX),
        },
        changed: nanoseconds(buf.stx_ctime),
    })
}

#[cfg(not(target_os = "linux"))]
pub(super) fn file_status(path: &Path) -> std::io::Result<FileStatus> {
    status_of_metadata(path)
}

fn status_of_metadata(path: &Path) -> std::io::Result<FileStatus> {
    use std::os::unix::fs::MetadataExt;

    let metadata = std::fs::metadata(path)?;
    let nanoseconds = |seconds: i64, nanoseconds: i64| {
        seconds
            .saturating_mul(NANOSECONDS)
            .saturating_add(nanoseconds)
    };
    let created = metadata
        .created()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|since| i64::try_from(since.as_nanos()).ok());
    Ok(FileStatus {
        identity: Identity {
            inode: metadata.ino(),
            created,
            mtime: nanoseconds(metadata.mtime(), metadata.mtime_nsec()),
            size: i64::try_from(metadata.size()).unwrap_or(i64::MAX),
        },
        changed: nanoseconds(metadata.ctime(), metadata.ctime_nsec()),
    })
}

// The arrival number a source takes
#[derive(Debug, PartialEq)]
pub(super) enum Arrival {
    // The number it keeps, if it has one
    Keep(Option<i64>),
    // The next number
    Next,
}

// The arrival number of a source, from the numbers of the rows of its files
// that the library had, at their paths or at others, which none are for a
// source new to the library. A new one takes the next number once its tags
// can be read, as long as a scan has finished on this database before
// (`numbering`): the files of the first scan, and of a database made again,
// were there before. One the library had keeps the number of its files, the
// latest of them, as when a sheet is put beside an audio file that came in
// later than the other; or else, if it was waiting, it takes the next
// number once its tags can be read
pub(super) fn arrival(had: &[Option<i64>], readable: bool, numbering: bool) -> Arrival {
    if had.is_empty() {
        return match (numbering, readable) {
            (false, _) => Arrival::Keep(None),
            (true, true) => Arrival::Next,
            (true, false) => Arrival::Keep(Some(WAITING)),
        };
    }
    let numbers = || had.iter().flatten().copied();
    if let Some(number) = numbers().filter(|number| *number > 0).max() {
        Arrival::Keep(Some(number))
    } else if numbers().any(|number| number == WAITING) {
        if readable {
            Arrival::Next
        } else {
            Arrival::Keep(Some(WAITING))
        }
    } else {
        Arrival::Keep(None)
    }
}

// When a source came into the library, in seconds, the first that applies:
// - `had`: when the library had it added, from its tracks or the times
//   kept through a new version of the schema, by its paths, or else from
//   the rows of the same files, at those paths or at others, so that a
//   file renamed, one whose sheet was taken away, and one that left and
//   came back keep their time, while one copied in again gets a new one;
// - in a music folder that was read whole by the scan that started at
//   `read`, its creation time if that's since then, as for a file ripped
//   or downloaded there, or else the time of this scan, which started at
//   `now`. A file moved in from another folder keeps its creation time, so
//   that an album ripped months ago and moved in today would otherwise be
//   among the oldest;
// - its creation time, as for the files a music folder has when it's first
//   read, which came into it before the library did.
// A creation time in the future is the scan's
pub(super) fn added_time(had: Option<i64>, created: i64, read: Option<i64>, now: i64) -> i64 {
    if let Some(added) = had {
        return added;
    }
    let created = created.min(now);
    match read {
        Some(read) if created < read => now,
        _ => created,
    }
}

// The last arrival number each library had when a scan that numbers its
// files now started, by the library's id, see `settled_arrival()`
static NUMBERING: std::sync::Mutex<Vec<(String, i64)>> = std::sync::Mutex::new(Vec::new());

fn numbering() -> std::sync::MutexGuard<'static, Vec<(String, i64)>> {
    NUMBERING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// The id of the library through `conn`, and the last arrival number it gave
pub(super) fn last_arrival(conn: &Connection) -> rusqlite::Result<(String, i64)> {
    conn.query_row(
        "SELECT library_id, last_arrival FROM library_state",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

// A scan that numbers the new files of a library, from before it writes
// its first chunk until this is dropped, after its last, see
// `settled_arrival()`
pub(super) struct Numbering {
    library_id: String,
}

impl Numbering {
    pub(super) fn start(conn: &Connection) -> rusqlite::Result<Self> {
        // Read under the lock, see `settled_arrival()`
        let mut numbering = numbering();
        let (library_id, last_arrival) = last_arrival(conn)?;
        numbering.push((library_id.clone(), last_arrival));
        Ok(Self { library_id })
    }
}

impl Drop for Numbering {
    fn drop(&mut self) {
        let mut numbering = numbering();
        if let Some(pos) = numbering
            .iter()
            .position(|(library_id, _)| *library_id == self.library_id)
        {
            numbering.swap_remove(pos);
        }
    }
}

// The id of the library through `conn`, and the last arrival number it gave
// that no scan is in the middle of giving: while a scan numbers files, the
// one it had when the scan started. A rule carried out in the middle of a
// scan can find half of an album, whose other tracks are in a chunk the
// scan hasn't written yet, and a rule that gives whole albums doesn't give
// it then; a queue that follows it would take in only the second half once
// the scan is over, if its number went past the first. Read before the
// files are: a scan reads its number under the same lock, so one that
// starts after this numbers only files past it, whatever the files read
// next are of. This blocks
pub(super) fn settled_arrival(conn: &Connection) -> rusqlite::Result<(String, i64)> {
    let numbering = numbering();
    let (library_id, last_arrival) = last_arrival(conn)?;
    let settled = numbering
        .iter()
        .filter(|(id, _)| *id == library_id)
        .map(|&(_, started)| started)
        .fold(last_arrival, i64::min);
    Ok((library_id, settled))
}

// What a scan knows of the library before it reads the files
pub(super) struct ScanState {
    // When this scan started, in seconds
    now: i64,
    // When the last scan that finished started, if one has
    last_scan: Option<i64>,
    // The music folders that the scans before read whole
    read_folders: Vec<PathBuf>,
}

impl ScanState {
    pub(super) fn read(conn: &Connection, now: i64) -> rusqlite::Result<Self> {
        let last_scan = conn
            .query_row("SELECT last_scan FROM library_state", [], |row| row.get(0))
            .optional()?
            .flatten();
        let read_folders = conn
            .prepare("SELECT path FROM read_folders")?
            .query_map([], |row| Ok(path_from_bytes(row.get(0)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            now,
            last_scan,
            read_folders,
        })
    }

    // When the last scan that finished started, if the music folder of a
    // file was read whole by it or one before it
    fn read_since(&self, path: &Path) -> Option<i64> {
        self.last_scan.filter(|_| {
            self.read_folders
                .iter()
                .any(|folder| path.starts_with(folder))
        })
    }
}

// What the library had of a file
struct SeenFile {
    identity: Option<Identity>,
    added: Option<i64>,
    arrival: Option<i64>,
}

impl SeenFile {
    fn of_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        let inode: Option<i64> = row.get(0)?;
        let identity = match (inode, row.get(2)?, row.get(3)?) {
            (Some(inode), Some(mtime), Some(size)) => Some(Identity {
                // As it was kept, see `Identity::kept_inode()`
                inode: inode.cast_unsigned(),
                created: row.get(1)?,
                mtime,
                size,
            }),
            _ => None,
        };
        Ok(Self {
            identity,
            added: row.get(4)?,
            arrival: row.get(5)?,
        })
    }
}

// The statements that read and write the files the library has had, in
// the transaction of a chunk of the scan: a file is looked for there,
// rather than in a list read before, as the files are written in the order
// they're read in, so that a second path to a file can come after the
// first one in the same chunk
pub(super) struct SeenFiles<'conn> {
    at_path: Statement<'conn>,
    by_inode: Statement<'conn>,
    write: Statement<'conn>,
    next_arrival: Statement<'conn>,
    moved_from: Statement<'conn>,
}

impl<'conn> SeenFiles<'conn> {
    pub(super) fn new(conn: &'conn Connection) -> rusqlite::Result<Self> {
        const COLUMNS: &str = "inode, created, mtime, size, added, arrival";
        Ok(Self {
            at_path: conn.prepare(&format!("SELECT {COLUMNS} FROM seen_files WHERE path = ?1"))?,
            by_inode: conn.prepare(&format!(
                "SELECT {COLUMNS} FROM seen_files WHERE inode = ?1 LIMIT {MAX_SAME_INODE}"
            ))?,
            // The whole row at the path: `record()` reads the rows of a
            // source's files first, and works out the added time and the
            // arrival number that the file keeps from them
            write: conn.prepare(
                "INSERT INTO seen_files (path, inode, created, mtime, size, added, arrival)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT (path) DO UPDATE SET
                     inode = excluded.inode, created = excluded.created,
                     mtime = excluded.mtime, size = excluded.size,
                     added = excluded.added, arrival = excluded.arrival",
            )?,
            next_arrival: conn.prepare(
                "UPDATE library_state SET last_arrival = last_arrival + 1 RETURNING last_arrival",
            )?,
            moved_from: conn.prepare(&format!(
                "SELECT path, inode, created, mtime, size FROM seen_files s
                 WHERE inode = ?1 AND path != ?2
                     AND EXISTS (SELECT 1 FROM tracks t WHERE t.file = s.path)
                 LIMIT {MAX_SAME_INODE}"
            ))?,
        })
    }

    // The path a source new to the library by its own had, when its first
    // file, `file` with `identity`, is the same as the file of tracks the
    // library still has at another path, as one renamed since the last
    // scan: their tracks are only deleted once the scan has read all the
    // files. None for two such paths, which tell nothing
    pub(super) fn moved_from(
        &mut self,
        file: &Path,
        identity: &Identity,
    ) -> rusqlite::Result<Option<PathBuf>> {
        if identity.inode == 0 {
            return Ok(None);
        }
        let mut found = Vec::new();
        let rows =
            self.moved_from
                .query_map(params![identity.kept_inode(), path_bytes(file)], |row| {
                    let other = Identity {
                        inode: identity.inode,
                        created: row.get(2)?,
                        mtime: row.get::<_, Option<i64>>(3)?.unwrap_or_default(),
                        size: row.get::<_, Option<i64>>(4)?.unwrap_or_default(),
                    };
                    Ok((path_from_bytes(row.get(0)?), other))
                })?;
        for row in rows {
            let (path, other) = row?;
            if other.is_same_file(identity) {
                found.push(path);
            }
        }
        Ok(match <[PathBuf; 1]>::try_from(found) {
            Ok([path]) => Some(path),
            Err(_) => None,
        })
    }

    // The next arrival number, for a file whose tracks changed while
    // something follows a smart playlist, see `changed_tracks`
    pub(super) fn next_number(&mut self) -> rusqlite::Result<i64> {
        self.next_arrival.query_row([], |row| row.get(0))
    }

    // Keeps what the scan read of the files of a source, the file the
    // tracks come from first (a sheet, or an audio file), with their
    // identities, and returns when the source was added, see `added_time()`.
    // `had` is when the library had it added by its paths, if it did; a new
    // one can count as added when the first of its files was created. A
    // source is new to the library when it has none of its paths, nor the
    // same files at other paths; it then takes an arrival number once its
    // tags can be read (`readable`), see `arrival()`. The rows at its paths
    // give it their numbers, but only the rows of the same files give it
    // their added times. So another file at a path the library has had
    // isn't an arrival, though its added time is its own: a tagger that
    // saves through a temporary file gives the file another inode and
    // creation time at the same path, which mustn't make it an arrival,
    // while an album copied in again under its old path is added again.
    // Each row of a source has its number, as the tracks of a sheet are
    // kept under the sheet's path, and those of a file without one under
    // the file's
    pub(super) fn record(
        &mut self,
        state: &ScanState,
        files: &[(&Path, Identity)],
        had: Option<i64>,
        readable: bool,
    ) -> rusqlite::Result<i64> {
        // A path that the tracks or the times kept have is one the library
        // has had, whose row is read below
        let mut numbers = Vec::new();
        if had.is_some() {
            numbers.push(None);
        }
        for (path, _) in files {
            if let Some(row) = self.at_path(path)? {
                numbers.push(row.arrival);
            }
        }
        // Once the files are known by their paths, as at each scan that
        // reads a changed file, nothing more is looked for
        let mut had = had;
        if had.is_none() {
            for (_, identity) in files {
                for row in self.same_files(identity)? {
                    numbers.push(row.arrival);
                    had = had.into_iter().chain(row.added).min();
                }
            }
        }
        let first = files.first().map(|(path, _)| *path);
        let read = first.and_then(|path| state.read_since(path));
        let created = files
            .iter()
            .map(|(_, identity)| identity.created_seconds())
            .min()
            .unwrap_or(i64::MAX);
        let added = added_time(had, created, read, state.now);
        let arrival = match arrival(&numbers, readable, state.last_scan.is_some()) {
            Arrival::Keep(number) => number,
            Arrival::Next => Some(self.next_arrival.query_row([], |row| row.get(0))?),
        };
        for (path, identity) in files {
            self.write.execute(params![
                path_bytes(path),
                identity.kept_inode(),
                identity.created,
                identity.mtime,
                identity.size,
                added,
                arrival,
            ])?;
        }
        Ok(added)
    }

    fn at_path(&mut self, path: &Path) -> rusqlite::Result<Option<SeenFile>> {
        self.at_path
            .query_row([path_bytes(path)], SeenFile::of_row)
            .optional()
    }

    // The rows of the same file, at its path or at others
    fn same_files(&mut self, identity: &Identity) -> rusqlite::Result<Vec<SeenFile>> {
        if identity.inode == 0 {
            return Ok(Vec::new());
        }
        let mut same = Vec::new();
        for row in self
            .by_inode
            .query_map([identity.kept_inode()], SeenFile::of_row)?
        {
            let row = row?;
            if row
                .identity
                .is_some_and(|other| other.is_same_file(identity))
            {
                same.push(row);
            }
        }
        Ok(same)
    }
}

// Keeps, once a scan has read the files without failing, the music folders
// it read whole and when it started, which tell the files that came in
// later, see `added_time()`. A folder isn't forgotten when it goes, as its
// files aren't
pub(super) fn finish_scan<'a>(
    conn: &Connection,
    read_whole: impl IntoIterator<Item = &'a Path>,
    started: i64,
) -> rusqlite::Result<()> {
    let mut insert = conn.prepare("INSERT OR IGNORE INTO read_folders (path) VALUES (?1)")?;
    for folder in read_whole {
        insert.execute([path_bytes(folder)])?;
    }
    conn.execute("UPDATE library_state SET last_scan = ?1", [started])?;
    Ok(())
}

// Adds the files whose tracks a new version of the schema drops to those
// the library has had, by their paths only: the tracks keep no inode, and
// the scan takes the identities of the files when it reads them again.
// They come from the times kept, see `keep_added_times()`, which also have
// the files of a drive that was away through an earlier version, which
// would otherwise be new when it's back. At every new version, as an older
// Dismas run in between drops the tracks without adding to these
pub(super) fn fill(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR IGNORE INTO seen_files (path) SELECT file FROM added_times",
        [],
    )?;
    Ok(())
}
