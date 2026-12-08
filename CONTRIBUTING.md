# Contribution guidelines

Thank you for considering contributing to Dismas!

You can help by reporting bugs, suggesting features, improving the
documentation, translating the strings added in Dismas, or writing code.

Dismas is a fork of [Amberol](https://gitlab.gnome.org/World/amberol), and is
not affiliated with the upstream project. Please don't report its bugs upstream
or send its changes there. Upstream doesn't accept contributions made with AI
tools, and much of Dismas was written with Claude.

## Reporting bugs

Open an issue on this repository's issue tracker, and include:

1. the version you're running (shown in About), or the commit you built from
2. your operating system, and whether you're running a Flatpak, the prebuilt
   tarball or a build from source
3. the steps to reproduce the issue
4. what you expected to happen
5. what happened instead; screenshots are welcome

If the issue includes a crash, also include:

1. any warnings printed in the terminal, or a debug log (see
   [`README.md`](./README.md#debug-logs))
2. a backtrace, from GDB or LLDB, or from running with `RUST_BACKTRACE=1`

Screen recordings are welcome as well, but describe the problem in enough
detail that someone can reproduce it without watching the video.

For small fixes, such as typos, comment clean-ups, CI or build changes, open a
pull request directly without filing an issue first.

### Security issues

Report security issues privately, through GitHub's private vulnerability
reporting, rather than in a public issue.

### Features and enhancements

When you propose a feature, explain:

1. what you're trying to achieve
2. how other applications handle it, if they do
3. any design changes it needs

For anything big, open an issue to discuss it before you start writing code.

## Use of AI tools

Contributions made with AI tools such as Claude are welcome, in code,
documentation, issues and artwork. Much of Dismas was written that way.

You remain responsible for what you submit:

- **Understand it.** Read and review the changes before opening a pull
  request, and be ready to explain them and answer questions about them.
- **Test it.** Build the app, run it, and run the checks below. Don't submit
  changes you haven't tried.
- **Keep it focused.** One change per pull request, matching the style of the
  code around it. Don't include unrelated reformatting or rewrites.
- **Credit it.** Note AI assistance in the commit message with a
  `Co-Authored-By:` trailer naming the tool, for example:

  ```plain
  Co-Authored-By: Claude <noreply@anthropic.com>
  ```

The repository has an [`AGENTS.md`](./AGENTS.md) file describing how the code
is organized, the conventions it follows, and how the documents are written.
It is written for coding agents, but people will find it useful too.

## Your first contribution

### Prerequisites

You will need what [building from source](./README.md#building-from-source)
needs, and GStreamer's plugins-good, without which the tests that play audio
pass without checking anything. To run all of the checks below, you'll also
want `desktop-file-utils`, `appstream`, `typos`, `reuse` (≥ 4), `cargo-deny`,
and rustfmt and clippy, which some distributions package apart from Rust.

GNOME Builder can also build the project from the Flatpak manifest of the
development version, `io.github.dachshund7.Dismas.Devel.json`, and download
the dependencies for you.

### Getting started

Fork this repository on GitHub and clone your fork:

```sh
git clone git@github.com:yourusername/dismas.git
cd dismas
```

Configure and build with Meson, which runs Cargo itself. Passing
`-Dprofile=development` makes a debug build, which compiles faster than the
default profile's `--release` build, logs at the debug level, and has the
`.Devel` app ID and the commit in its version. Outside Flatpak, it shares its
library, playlists and settings with any other Dismas you run:

```sh
meson setup _build -Dprofile=development
meson compile -C _build
```

Run the app without installing it:

```sh
meson devenv -C _build ./src/dismas
```

Run `meson setup` before using Cargo directly. It generates `src/config.rs`,
which Cargo, rustfmt and clippy need.

Create a branch to work on:

```sh
git switch -c your-branch
```

When you're done, push the branch to your fork and open a pull request.

### Checks

CI runs these on every pull request, but it's quicker to run them before you
push:

```sh
build-aux/checks.sh                         # cargo fmt, typos, POTFILES.in, resource order
cargo clippy --all-targets -- -D warnings
cargo test
meson test -C _build                        # desktop file, metainfo and schema, reuse, checks.sh
reuse lint                                  # SPDX headers; needs reuse ≥ 4
cargo deny check advisories                 # when changing dependencies
```

Every source file needs `SPDX-FileCopyrightText` and `SPDX-License-Identifier`
headers; [`REUSE.toml`](./REUSE.toml) gives them for the files that have none
of their own. If you change `Cargo.toml`, commit the updated `Cargo.lock` as
well: CI checks that the build leaves `Cargo.lock` unchanged.

### Translations

The `po/*.po` files come from upstream Amberol's translators, so leave the
existing translations alone. Strings added in Dismas appear in English until
someone translates them here, and so do translations that spelled or declined
the name "Amberol" where putting "Dismas" in its place wasn't enough. If you
add translatable files, list them in `po/POTFILES.in`.

### Commit messages

Format commit messages like this:

```plain
Short explanation of the commit

Longer explanation of exactly what changed, whether any external or
private interfaces changed, what bugs were fixed (with an issue reference
if there is one) and so forth. Be concise but not too brief.

Closes #1234
```

- The first line is a single sentence of at most 72 characters. Start it
  with a capital letter, unless it starts with a lowercase identifier, and
  don't end it with a period. Follow it with a blank line.
- The body is ordinary prose. Explain **why** you changed something; the
  diff already shows how.
- If the commit addresses an issue, use `Closes #1234` or `Fixes #1234`, and
  GitHub will close the issue when the pull request is merged.
- When committing someone else's work, use `--author`, e.g.
  `git commit --author "Joe Coder <joe@coder.org>"`.
