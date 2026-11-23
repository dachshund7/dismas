# SPDX-FileCopyrightText: 2022  Emmanuele Bassi
# SPDX-License-Identifier: GPL-3.0-or-later

subdir('gtk')

pkgdatadir = get_option('prefix') / get_option('datadir') / meson.project_name()

gnome.compile_resources('dismas',
  'dismas.gresource.xml',
  gresource_bundle: true,
  dependencies: blueprints,
  install: true,
  install_dir: pkgdatadir,
)

conf = configuration_data()
conf.set_quoted('VERSION', '@0@@1@'.format(meson.project_version(), version_suffix))
conf.set_quoted('GETTEXT_PACKAGE', 'dismas')
conf.set_quoted('LOCALEDIR', get_option('prefix') / get_option('localedir'))
conf.set_quoted('PKGDATADIR', pkgdatadir)
conf.set_quoted('APPLICATION_ID', application_id)
conf.set_quoted('PROFILE', get_option('profile'))

config_rs = configure_file(
  input: 'config.rs.in',
  output: 'config.rs',
  configuration: conf
)

# Cargo builds from the source tree, so config.rs is copied there: at
# setup, for Cargo, rustfmt and clippy run by hand, and again before each
# build (`copy_config` below), as another build folder's setup copies its
# own over it, which would build this folder's binary with that one's app
# ID and paths
config_source = meson.project_build_root() / 'src' / 'config.rs'
config_dest = meson.project_source_root() / 'src' / 'config.rs'
run_command('cp', config_source, config_dest, check: true)

# Only when it differs, as Cargo builds the crate again whenever the file
# is newer, even with the same contents. Meson quotes the shell's `||`,
# so it's run in a shell of its own
copy_config = [
  'sh', '-c', 'cmp -s "$1" "$2" || cp "$1" "$2"', 'sh',
  config_source, config_dest,
]

cargo_options = [ '--manifest-path', meson.project_source_root() / 'Cargo.toml' ]
cargo_options += [ '--target-dir', meson.project_build_root() / 'src' ]

if get_option('profile') == 'default'
  cargo_options += [ '--release' ]
  rust_target = 'release'
  message('Building in release mode')
else
  rust_target = 'debug'
  message('Building in debug mode')
endif

cargo_env = [ 'CARGO_HOME=' + meson.project_build_root() / 'cargo-home' ]

cargo_release = custom_target(
  'cargo-build',
  build_by_default: true,
  build_always_stale: true,
  output: meson.project_name(),
  console: true,
  install: true,
  install_dir: get_option('bindir'),
  command: [
    copy_config,
    '&&',
    'env',
    cargo_env,
    cargo, 'build',
    cargo_options,
    '&&',
    'cp', 'src' / rust_target / meson.project_name(), '@OUTPUT@',
  ],
)
