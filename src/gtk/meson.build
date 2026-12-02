# SPDX-FileCopyrightText: 2025  Emmanuele Bassi
# SPDX-License-Identifier: GPL-3.0-or-later

# Each Blueprint file compiles to a .ui file of the same name. They're
# listed as outputs, so that Ninja knows the resource bundle, whose
# dependency file names them, is out of date once they're compiled again
blueprint_names = [
  'playback-control',
  'album-tracks',
  'library-view',
  'lyrics-view',
  'page-switcher',
  'playlist-view',
  'playlists-page',
  'preferences-dialog',
  'primary-menu',
  'queue-row',
  'shortcuts-dialog',
  'smart-playlist-dialog',
  'track-cover',
  'track-details',
  'track-info-dialog',
  'volume-control',
  'window',
  'zoom-row',
]
blueprint_files = []
blueprint_outputs = []
foreach name : blueprint_names
  blueprint_files += files(name + '.blp')
  blueprint_outputs += name + '.ui'
endforeach

blueprints = custom_target('blueprints',
  input: blueprint_files,
  output: blueprint_outputs,
  command: [
    find_program('blueprint-compiler'),
    'batch-compile',
    '@OUTDIR@',
    '@CURRENT_SOURCE_DIR@',
    '@INPUT@',
  ],
)
