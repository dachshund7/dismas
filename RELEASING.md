Releasing Dismas
================

QA Plan
-------

1. First run
  - Copying Amberol's changed settings (window size, Match Cover Art,
    ReplayGain, background playback), when Amberol is installed
  - Scanning the Music folder
2. Albums and works
  - Sorting: artist, title, year, date added
  - Search, with fields such as `composer:` and `year:<1970`, and a
    mistake, which says why it finds nothing
  - The Composers and Performers lists, and the heart beside the search
  - Open an album; play it; add it to the queue; its menu: Play Next, Add
    to Playlist, Open Booklet
  - The Tracks toggle (Ctrl+T): an album opened with it on lists only the
    tracks that match, and the covers say how many do
  - The Works page: open a work, play one of its recordings; Go to Work
    from a track
  - Select albums and tracks, with Shift+click and Ctrl+A
  - Make the covers larger and smaller: Ctrl+plus, Ctrl+minus, Ctrl+0,
    Ctrl and the mouse wheel
  - Music folders in Preferences: add one, remove one and undo, and
    unplug or rename one, whose albums are hidden until it's back
  - Add, change and remove a file in the music folders while Dismas runs
  - Files that only GStreamer reads, such as Ogg FLAC, Matroska and WMA, in
    the Flatpak and the tarball, as they're read in a sandbox
3. Player
  - Play/pause, with Space too
  - Previous/next
  - Scrubbing
  - Volume; mute and unmute, also after quitting while muted
  - Sleep timer, stopping right away and finishing the track; Stop After
    This Track and This Work
  - Lyrics, plain and synchronized; click a line to play from it
  - ReplayGain: Album, Track, Automatic, and the pre-amp
4. Queue
  - Open folder; open file; drag and drop
  - Shuffle, and putting back the order from before
  - Repeat: all, one, continuous
  - Search, and playing only the tracks it found
  - Drag to reorder; Alt+Up and Alt+Down
  - Play Next and Add to Playlist, in the menu of a track
  - Sort, and its Undo
  - Select; remove track; remove all; Undo
  - Toggle the playlist pane
5. Playlists
  - Save the queue as a playlist; create, rename, delete
  - Switch between playlists
  - Click a playlist or a smart playlist: its tracks show in the pane while
    what plays goes on; Play there, and Play Next and Add
  - Import and export M3U
  - Restore the queue at startup, resuming paused at the same track and
    position
  - Smart playlists; favorites
  - New Smart Playlist: a rule from Examples, one with a mistake, which
    can't be saved; Edit…, Export… and Delete… in its menu; Edit a Copy… of
    Not Heard Lately; Save Search as Smart Playlist… on the Albums and Works
    pages
  - Play a smart playlist without a limit, then copy an album that its
    rule picks into a music folder: the queue takes it in, and Stop Adding
    New Tracks, in the Queue row's menu, ends it
6. Desktop
  - Media keys and the media controls of the desktop (MPRIS), with the
    volume, Shuffle and seeking
  - Playing in the background, and the tray icon
  - The menus of tracks and albums with the Menu key, and the names that
    a screen reader reads

Release
-------

Versions are the year and month of the release, e.g. `2026.10` for October
2026. A second release in the same month adds a number: `2026.10.1`,
`2026.10.2`, and so on. Since the next version depends on when it's
released, set it when releasing, not after.

Checklist for a release.

- [ ] Set the project version in [`meson.build`](./meson.build)
- [ ] Update the [change log](./CHANGES.md), with the version's heading
  dated the day of the tag
  - [ ] **Added**: New features, settings, UI, translations
  - [ ] **Changed**: UI updates, improvements, translation updates
  - [ ] **Fixed**: bug fixes, with reference
  - [ ] **Removed**: Removed features, settings, UI; **IMPORTANT**: anything
    inside this list requires a version bump
- [ ] Update the [metainfo](./data/io.github.dachshund7.Dismas.metainfo.xml.in.in)
  - [ ] New `<release>` element, with the same date as the change log
  - [ ] *Optional*: new screenshots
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
  that main now has may link to sections that only they add
- [ ] Check the metainfo's links, which point at main. After a build, run
  this in the repository folder:

  ```sh
  appstreamcli validate --explain _build/data/io.github.dachshund7.Dismas.metainfo.xml
  ```

  Unlike the build's test, which passes `--no-net`, it fetches each link, so
  it finds a screenshot that wasn't committed or pushed. A missing file is
  fixed by pushing it to main, without a new tag
- [ ] Check the draft's files and notes, wait until the CI workflow has
  passed on the release commit and the last run of the Advisories workflow
  on main has passed too, and publish the draft. The releases are
  immutable (Settings → General → Releases): once published, a release's
  tag and files can't be changed, so a mistake found afterwards needs a new
  version

Dependencies
------------

At the start of each cycle, right after a release, on the branch for the
next one, so that the new versions are used for a month before they ship:

- [ ] `cargo update`, then build and run the tests
- [ ] `cargo update --verbose` lists the crates with newer versions that
  `Cargo.toml` doesn't allow, as `Unchanged … (available: …)`; take the
  ones worth the changes they need. For lofty, `cargo test lofty_gaps`
  says what to change (see AGENTS.md)
- [ ] On a new release of lofty, rebase the fork's `chapter-depth-limit`
  commit onto it, push it, and pin the new hash in `Cargo.toml`'s
  `[patch.crates-io]`; or drop the patch once lofty limits how deep
  chapter frames nest itself
- [ ] Update the actions in `.github/workflows/`, in all the files
  together, to releases at least two weeks old: pinned to the release's
  commit, with the release in the comment. The Advisories workflow's zizmor
  job checks each commit against the release its comment names; to check
  them before pushing, run `GH_TOKEN=$(gh auth token) zizmor
  .github/workflows/`
- [ ] When a new GNOME runtime is out (in March and September), move the
  `runtime-version` of both Flatpak manifests and the `gnome-NN` image of
  the CI and Release workflows to it, together
- [ ] When a new Fedora is out (in April and October), move the
  `fedora:NN` image of the CI and Release workflows to it, together

When the Advisories workflow fails, read the advisory:

- If Dismas reaches the code it's about, update the crate on main (`cargo
  update -p <crate>`), release a new version with it, e.g. `2026.11.1`,
  and rebase the branch for the next release on main
- Otherwise, add the advisory's ID to `ignore` in
  [`deny.toml`](./deny.toml), with the reason
