# Releasing Dismas

## QA Plan

### 1. First run

- [ ] Copying Amberol's changed settings (window size, Match Cover Art,
  ReplayGain, background playback), when Amberol is installed
- [ ] Scanning the Music folder

### 2. Albums and works

- [ ] Sorting: artist, title, Released, Original Release, Recorded, date
  added (ascending and descending)
- [ ] Search, with fields such as `composer:` and `year:<1970`, and a
  mistake, which says why it finds nothing
- [ ] The Composers and Performers lists, and Show Only Favorite Albums
  beside the search
- [ ] Open an album; play it; add it to the queue; its menu: Play Next, Add
  to Playlist, Open Booklet
- [ ] Take Only the Matching Tracks (Ctrl+T): an album opened with it on
  lists only the tracks that match, Show Whole Album restores the rest, and
  the covers say how many match
- [ ] The Works page: open a work, play one of its recordings, sort by
  Catalog and by Composed; Go to Work from a track
- [ ] Select albums and tracks, with Shift+click and Ctrl+A
- [ ] Make the covers larger and smaller: Ctrl+plus, Ctrl+minus, Ctrl+0,
  Ctrl and the mouse wheel
- [ ] Music folders in Preferences: add one, remove one and undo, and
  unplug or rename one, whose albums are hidden until it's back
- [ ] Add, change, rename/move and remove a file in the music folders while
  Dismas runs (a renamed or moved file keeps its place in the queue and
  playlists, its resume point, its plays and its favorite heart)
- [ ] Files that only GStreamer reads, such as Ogg FLAC, Matroska and WMA, in
  the Flatpak and the tarball, as they're read in a sandbox

### 3. Player

- [ ] Play/pause, with Space too
- [ ] Previous/next, gapless playback, and tracks from a CUE sheet
- [ ] Scrubbing (waveform and plain seek bar)
- [ ] Volume; mute and unmute, also after quitting while muted
- [ ] Sleep timer, stopping right away and finishing the track; Stop After
  This Track and Stop After This Work from a track's menu in the queue
- [ ] Lyrics, plain and synchronized; click a line to play from it; zoom
- [ ] ReplayGain: Automatic, Album, Track, Disabled, and the pre-amp
- [ ] Match Cover Art (light and dark styles), Zen Mode, and fullscreen (F11)

### 4. Queue

- [ ] Add Tracks… and Add Folder…; drag and drop (including between tracks)
- [ ] Shuffle, and putting back the order from before
- [ ] Repeat: Do Not Repeat, Repeat All Tracks, Repeat the Current Track
- [ ] Search, and playing only the tracks it found
- [ ] Drag to reorder; Alt+Up and Alt+Down
- [ ] Play Next and Add to Playlist, in the menu of a track
- [ ] Sort (including Released, Original Release and Recorded), reverse
  order, and Undo
- [ ] Select; remove track; remove all; Undo
- [ ] Toggle the playlist pane

### 5. Playlists

- [ ] Save the queue as a playlist; create, rename, delete
- [ ] Switch between playlists
- [ ] Click a playlist or a smart playlist: its tracks show in the pane while
  what plays goes on; Play there, and Play Next and Add
- [ ] Import and export M3U; Keep a Copy in the Export Folder (saved and
  smart playlists), Absolute Paths and per-folder export paths in Preferences
- [ ] Find Missing Tracks on a playlist with moved files
- [ ] Restore the queue at startup, resuming paused at the same track and
  position
- [ ] Smart playlists; favorites (tracks, albums, works and recordings)
- [ ] New Smart Playlist: a rule from Examples, one with a mistake, which
  can't be saved; Open as a Search, Edit…, Export… and Delete… in its menu;
  Edit a Copy… of Not Heard Lately; Save Search as Smart Playlist… on the
  Albums and Works pages
- [ ] Play a smart playlist without a limit, then copy an album that its
  rule picks into a music folder: the queue takes it in (with the sparkle
  mark), and Stop Adding New Tracks, in the Queue row's menu or the pane
  title's menu, ends it
- [ ] Play a smart playlist with a limit and Keep Going: the queue adds more
  tracks as it's about to end

### 6. Desktop

- [ ] Media keys and the media controls of the desktop (MPRIS), with the
  volume, Shuffle and seeking
- [ ] Playing in the background, and the tray icon
- [ ] Narrow window layout (360 px) across all pages
- [ ] The menus of tracks, albums and playlists with the Menu key, and the
  names that a screen reader reads

## Release

Versions are the year and month of the release, e.g. `2026.10` for October
2026. A second release in the same month adds a number: `2026.10.1`,
`2026.10.2`, and so on. Since the next version depends on when it's
released, set it when releasing, not after.

Checklist for a release:

- [ ] Set the project version in [`meson.build`](./meson.build)
- [ ] Update the [change log](./CHANGES.md), moving the `[unreleased]`
  entries under a heading dated the day of the tag (`## [$VERSION] -
  YYYY-MM-DD`, which `.github/workflows/release.yml` parses for the release
  notes) and leaving a fresh empty `## [unreleased]` section at the top.
  Omit empty subsections:
  - [ ] **Added**: new features, settings, UI, translations
  - [ ] **Changed**: UI updates, improvements, translation updates
  - [ ] **Fixed**: bug fixes (with issue reference if there is one)
  - [ ] **Removed**: removed features, settings, UI; **IMPORTANT**: anything
    inside this list requires a version bump
- [ ] Update the [metainfo](./data/io.github.dachshund7.Dismas.metainfo.xml.in.in)
  - [ ] New `<release>` element, with the same version and date as the change
    log
  - [ ] *Optional*: new screenshots
- [ ] Run the local checks (`build-aux/checks.sh`,
  `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  `meson test -C _build`, `reuse lint`)
- [ ] Run the Release workflow by hand on the branch to release, and try the
  Flatpak and the tarball from the run's artifacts. CI doesn't build them
  with the release's optimizations (LTO), so this is the only build like the
  release's before the tag
- [ ] `git commit -m 'Release Dismas $VERSION'`
- [ ] `git tag -s $VERSION -m "Dismas $VERSION"`
- [ ] `git push origin HEAD && git push origin $VERSION`; the tag makes the
  Release workflow build the Flatpak and the prebuilt tarball, and put them
  in a draft release as `dismas.flatpak` and `dismas-$VERSION-x86_64.tar.xz`,
  with the version's section of the change log as its notes
- [ ] Push the wiki's changes for this release, once its pages call it by
  this version. In the wiki,
  `grep -n -e 'after <last version>' -e '<planned version>' *.md`
  finds where they still call it the release after the last one, or name
  a planned version that a release in another month changes. The README
  that `main` now has may link to sections that only they add
- [ ] Check the metainfo's links, which point at `main`. After a build, run
  this in the repository folder, with `.Devel` before `.metainfo` if
  `_build` has the development profile:

  ```sh
  appstreamcli validate --explain _build/data/io.github.dachshund7.Dismas.metainfo.xml
  ```

  Unlike the build's test, which passes `--no-net`, it fetches each link, so
  it finds a screenshot that wasn't committed or pushed. A missing file is
  fixed by pushing it to `main`, without a new tag
- [ ] Check the draft's files and notes, wait until the CI workflow has
  passed on the release commit and the last run of the Advisories workflow
  on `main` has passed too, and publish the draft. The releases are
  immutable (Settings → General → Releases): once published, a release's
  tag and files can't be changed, so a mistake found afterwards needs a new
  version

## Dependencies

At the start of each cycle, right after a release, on the branch for the
next one, so that the new versions are used for a month before they ship:

- [ ] `cargo update`, then build and run the tests
- [ ] `cargo update --verbose` lists the crates with newer versions that
  `Cargo.toml` doesn't allow, as `Unchanged … (available: …)`; take the
  ones worth the changes they need. For lofty, `cargo test lofty_gaps`
  says what to change (see [`AGENTS.md`](./AGENTS.md))
- [ ] On a new release of lofty, rebase the fork's `chapter-depth-limit`
  branch onto it, push it, and pin its new head in `Cargo.toml`'s
  `[patch.crates-io]`. The branch has two commits: a limit on how deep
  chapter frames nest, and an index of the frames read; drop each once
  lofty does the same itself, and the patch once neither is left. Before
  pushing, tag the head it replaces as `chapter-depth-limit-<its lofty
  version>` and push the tag: the Flatpak and a build from git fetch the
  pinned commit from GitHub, so a release that pins it needs it kept on a
  branch or a tag. On a release that `Cargo.toml`'s `lofty = "…"` doesn't
  allow, such as 0.26 after 0.25, move it too, or Cargo leaves the patch
  unused with only a warning and builds lofty without the fixes.
  `cargo update --verbose` doesn't list lofty, as the patch replaces it:
  `cargo search lofty` gives the latest release
- [ ] Update the actions in `.github/workflows/`, in all the files
  together, to releases at least two weeks old: pinned to the release's
  commit, with the release in the comment. The Advisories workflow's zizmor
  job checks each commit against the release its comment names; to check
  them before pushing, run:

  ```sh
  GH_TOKEN=$(gh auth token) zizmor .github/workflows/
  ```
- [ ] When a new GNOME runtime is out (in March and September), move the
  `runtime-version` of both Flatpak manifests and the `gnome-NN` image of
  the CI and Release workflows to it, together
- [ ] When a new Fedora is out (in April and October), move the
  `fedora:NN` image of the CI and Release workflows (and the note in
  [`AGENTS.md`](./AGENTS.md)) to it, together

When the Advisories workflow fails, read the advisory:

- If Dismas reaches the code it's about, update the crate on `main`
  (`cargo update -p <crate>`), release a new version with it, e.g.
  `2026.11.1`, and rebase the branch for the next release on `main`
- Otherwise, add the advisory's ID to `ignore` in
  [`deny.toml`](./deny.toml), with the reason
