// SPDX-FileCopyrightText: 2022  Emmanuele Bassi
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{
    cell::{Cell, RefCell},
    time::Duration,
};

use glib::clone;
use gst::prelude::*;
use gtk::{gio, glib, prelude::*, subclass::prelude::*};
use log::{debug, warn};

use crate::{
    audio::{Controller, PlaybackState, RepeatMode, Track},
    utils,
};

// The folder of the cached waveforms
pub(crate) fn cache_dir() -> std::path::PathBuf {
    glib::user_cache_dir().join("dismas").join("waveforms")
}

fn cache_path(uuid: &str) -> std::path::PathBuf {
    cache_dir().join(format!("{uuid}.peaks"))
}

fn json_cache_path(uuid: &str) -> std::path::PathBuf {
    cache_dir().join(format!("{uuid}.json"))
}

// The cached waveform starts with these, and the version of its format
const PEAKS_MAGIC: &[u8; 4] = b"DSMW";
const PEAKS_VERSION: u8 = 1;

// The peaks of the two channels, from 0 to 1, each as a little-endian u16.
// That's 4 bytes for each quarter of a second, rather than about 40 as
// JSON; a u8 would leave a quiet track a few levels, as each channel is
// scaled by its loudest peak to be drawn
fn encode_peaks(peaks: &[(f64, f64)]) -> Vec<u8> {
    let level = |peak: f64| (peak.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16;
    let mut bytes = Vec::with_capacity(5 + peaks.len() * 4);
    bytes.extend(PEAKS_MAGIC);
    bytes.push(PEAKS_VERSION);
    for &(left, right) in peaks {
        bytes.extend(level(left).to_le_bytes());
        bytes.extend(level(right).to_le_bytes());
    }
    bytes
}

// A file of more peaks than are kept isn't read: one cached before there
// was a limit is made again, see `MAX_PEAKS`
fn decode_peaks(bytes: &[u8]) -> Option<Vec<(f64, f64)>> {
    if bytes.len() > PEAKS_MAGIC.len() + 1 + 4 * MAX_PEAKS {
        return None;
    }
    let pairs = bytes
        .strip_prefix(PEAKS_MAGIC)?
        .strip_prefix(&[PEAKS_VERSION])?;
    let (pairs, rest) = pairs.as_chunks::<4>();
    if !rest.is_empty() {
        return None;
    }
    let peak = |low: u8, high: u8| f64::from(u16::from_le_bytes([low, high])) / f64::from(u16::MAX);
    Some(
        pairs
            .iter()
            .map(|&[a, b, c, d]| (peak(a, b), peak(c, d)))
            .collect(),
    )
}

// The most peaks a waveform keeps. Past them, each two neighbours become
// one, see `push_peak()`: the length of a track isn't that of its file, as
// a crafted file of a few kilobytes can hold weeks of silence, and the view
// draws a few hundred bars. At a peak for each quarter of a second, a track
// of over an hour keeps them all
const MAX_PEAKS: usize = 16 * 1024;

// How much of the track each peak stands for, in levels of the pipeline,
// and how many of them the last one has had, see `push_peak()`
#[derive(Clone, Copy, Debug, PartialEq)]
struct Envelope {
    span: usize,
    filled: usize,
}

impl Default for Envelope {
    fn default() -> Self {
        Self { span: 1, filled: 0 }
    }
}

// Adds the peak of a level to the waveform: as a peak of its own, or into
// the last one until it stands for as much of the track as the others.
// Once there are `MAX_PEAKS`, each two neighbours become one, which keeps
// the louder of them, so that the waveform keeps its shape
fn push_peak(peaks: &mut Vec<(f64, f64)>, envelope: &mut Envelope, peak: (f64, f64)) {
    let louder = |a: (f64, f64), b: (f64, f64)| (a.0.max(b.0), a.1.max(b.1));
    if envelope.filled > 0
        && envelope.filled < envelope.span
        && let Some(last) = peaks.last_mut()
    {
        *last = louder(*last, peak);
        envelope.filled += 1;
        return;
    }
    if peaks.len() >= MAX_PEAKS {
        *peaks = peaks
            .chunks(2)
            .map(|pair| pair.iter().copied().fold((0.0, 0.0), louder))
            .collect();
        envelope.span *= 2;
    }
    peaks.push(peak);
    envelope.filled = 1;
}

fn save_peaks(path: &std::path::Path, peaks: &[(f64, f64)]) {
    if let Some(dir) = path.parent() {
        glib::mkdir_with_parents(dir, 0o700);
    }
    let path = path.to_path_buf();
    gio::File::for_path(&path).replace_contents_async(
        encode_peaks(peaks),
        None,
        false,
        gio::FileCreateFlags::NONE,
        gio::Cancellable::NONE,
        move |res| match res {
            Ok(_) => debug!("Waveform cached at: {path:?}"),
            Err((_, e)) => warn!("Unable to cache the waveform at {path:?}: {e}"),
        },
    );
}

mod imp {
    use super::*;

    #[derive(Debug, glib::Properties)]
    #[properties(wrapper_type = super::WaveformGenerator)]
    pub(crate) struct WaveformGenerator {
        pub(crate) track: RefCell<Option<Track>>,
        #[property(name = "has-peaks", get = |imp: &Self| imp.peaks.borrow().is_some(), type = bool)]
        pub(crate) peaks: RefCell<Option<Vec<(f64, f64)>>>,
        // How the pipeline's levels go into the peaks, see `push_peak()`
        pub(super) envelope: Cell<Envelope>,
        pub(crate) pipeline: RefCell<Option<(gst::Element, gst::bus::BusWatchGuard)>>,
        // Changes with each load of the peaks, for another track or as the
        // waveform is turned off or on, so that a read of the cache that
        // was under way is left out once it's done
        pub(crate) loads: Cell<u64>,
        pub(crate) settings: gio::Settings,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for WaveformGenerator {
        const NAME: &'static str = "WaveformGenerator";
        type Type = super::WaveformGenerator;

        fn new() -> Self {
            Self {
                track: RefCell::default(),
                peaks: RefCell::default(),
                envelope: Cell::default(),
                pipeline: RefCell::default(),
                loads: Cell::new(0),
                settings: utils::settings_manager(),
            }
        }
    }

    #[glib::derived_properties]
    impl ObjectImpl for WaveformGenerator {
        fn constructed(&self) {
            self.parent_constructed();

            // Turning the waveform off stops making it, and turning it on
            // makes the one of the current track
            self.settings.connect_changed(
                Some("show-waveform"),
                clone!(
                    #[weak(rename_to = this)]
                    self.obj(),
                    move |_, _| this.load_peaks()
                ),
            );
        }

        fn dispose(&self) {
            self.obj().stop_pipeline();
        }
    }
}

glib::wrapper! {
    pub(crate) struct WaveformGenerator(ObjectSubclass<imp::WaveformGenerator>);
}

impl Default for WaveformGenerator {
    fn default() -> Self {
        glib::Object::new()
    }
}

impl Controller for WaveformGenerator {
    fn set_playback_state(&self, _playback_state: PlaybackState) {}

    fn set_track(&self, track: &Track) {
        // A track that repeats keeps its peaks, or the pipeline making them,
        // which starts them empty
        let imp = self.imp();
        if imp.track.borrow().as_ref() == Some(track) && imp.peaks.borrow().is_some() {
            return;
        }
        imp.track.replace(Some(track.clone()));
        self.load_peaks();
    }

    // The queue emptied: the pipeline stops, rather than read the last
    // track to its end, and a read of the cache under way is left out
    fn clear_track(&self) {
        let imp = self.imp();
        imp.track.replace(None);
        imp.loads.set(imp.loads.get().wrapping_add(1));
        self.stop_pipeline();
        self.clear_peaks();
    }

    fn set_position(&self, _position: Duration, _notify: bool) {}
    fn set_repeat_mode(&self, _mode: RepeatMode) {}
}

impl WaveformGenerator {
    pub(crate) fn new() -> Self {
        WaveformGenerator::default()
    }

    pub(crate) fn peaks(&self) -> Option<Vec<(f64, f64)>> {
        (*self.imp().peaks.borrow()).as_ref().cloned()
    }

    // Shows the peaks once the pipeline is done, and caches them if it read
    // the whole track. The peaks of a pipeline that failed, e.g. without
    // the decoder for the track, are not cached, so they are read again
    // the next time; they are still shown, if there are any
    fn finish_peaks(&self, complete: bool) {
        if !complete {
            if self
                .imp()
                .peaks
                .borrow()
                .as_ref()
                .is_some_and(Vec::is_empty)
            {
                self.imp().peaks.replace(None);
            }
            self.notify_has_peaks();
            return;
        }

        if let Some(uuid) = self.imp().track.borrow().as_ref().and_then(Track::uuid)
            && let Some(peaks) = self.imp().peaks.borrow().as_ref()
        {
            save_peaks(&cache_path(&uuid), peaks);
        }

        self.notify_has_peaks();
    }

    async fn load_peaks_cache(&self, load: u64, uuid: String) {
        let path = cache_path(&uuid);
        let contents = gio::File::for_path(&path).load_contents_future().await;
        let peaks = if let Ok((bytes, _)) = contents {
            decode_peaks(&bytes)
        } else {
            // Cached by an older version, as JSON, which is converted
            let json = gio::File::for_path(json_cache_path(&uuid))
                .load_contents_future()
                .await;
            let peaks = json
                .ok()
                .and_then(|(bytes, _)| serde_json::from_slice::<Vec<(f64, f64)>>(&bytes).ok())
                .filter(|peaks| peaks.len() <= MAX_PEAKS);
            if let Some(peaks) = &peaks {
                save_peaks(&path, peaks);
                let json = json_cache_path(&uuid);
                gio::spawn_blocking(move || std::fs::remove_file(json));
            }
            peaks
        };

        // Another track might have been set while we were loading, or the
        // waveform turned off
        if self.imp().loads.get() != load {
            return;
        }

        if let Some(peaks) = peaks {
            debug!("Loaded cached waveform file");
            // Used, so it's kept when old caches are cleaned up
            gio::spawn_blocking(move || utils::touch(&path));
            self.imp().peaks.replace(Some(peaks));
            self.notify_has_peaks();
        } else {
            debug!("No cached waveform");
            self.generate_peaks();
        }
    }

    fn load_peaks(&self) {
        let load = self.imp().loads.get().wrapping_add(1);
        self.imp().loads.set(load);
        // The pipeline of the previous track would otherwise keep adding
        // its peaks to the ones of this track, and save them as its own
        self.stop_pipeline();

        // The player shows a seek bar instead, so the track isn't read
        // a second time, and nothing is cached
        if !self.imp().settings.boolean("show-waveform") {
            self.clear_peaks();
            return;
        }

        let track = match self.imp().track.borrow().as_ref() {
            Some(s) => s.clone(),
            None => return,
        };

        if let Some(uuid) = track.uuid() {
            let ctx = glib::MainContext::default();
            ctx.spawn_local(clone!(
                #[weak(rename_to = this)]
                self,
                async move { this.load_peaks_cache(load, uuid).await }
            ));
        } else {
            // Without a name for its cache, there's no waveform to show;
            // the previous track's would stay otherwise
            self.clear_peaks();
        }
    }

    // Drops the peaks, and the view draws the waveform flat
    fn clear_peaks(&self) {
        self.imp().peaks.replace(None);
        self.notify_has_peaks();
    }

    // Stops generating the peaks, if a pipeline is running
    fn stop_pipeline(&self) {
        if let Some((pipeline, _bus_watch)) = self.imp().pipeline.take() {
            pipeline.send_event(gst::event::Eos::new());
            match pipeline.set_state(gst::State::Null) {
                Ok(_) => {}
                Err(err) => warn!("Unable to set existing pipeline to Null state: {err}"),
            }
        }
    }

    fn generate_peaks(&self) {
        self.stop_pipeline();

        let Some(track) = self.imp().track.borrow().clone() else {
            self.clear_peaks();
            return;
        };

        // Reset the peaks vector. The view draws the waveform flat until
        // the peaks are ready, rather than keep the previous track's; a
        // waveform from the cache comes soon enough to replace the
        // previous one directly
        let peaks: Vec<(f64, f64)> = Vec::new();
        self.imp().peaks.replace(Some(peaks));
        self.imp().envelope.take();
        self.notify_has_peaks();

        let pipeline_str = "uridecodebin name=uridecodebin ! audioconvert ! audio/x-raw,channels=2 ! level name=level interval=250000000 ! fakesink name=faked";
        let pipeline = match gst::parse::launch(pipeline_str) {
            Ok(pipeline) => pipeline,
            Err(err) => {
                warn!("Unable to generate the waveform: {err}");
                self.clear_peaks();
                return;
            }
        };

        let uridecodebin = pipeline
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .by_name("uridecodebin")
            .unwrap();
        uridecodebin.set_property("uri", track.audio_uri());
        skip_video_decoders(&uridecodebin);

        // A track of a CUE sheet is a part of its file, which the pipeline
        // seeks to once it's ready
        let (start, end) = track.segment();
        let segment = (!start.is_zero() || end.is_some()).then(|| {
            let clock_time = |d: Duration| gst::ClockTime::from_nseconds(d.as_nanos() as u64);
            (clock_time(start), end.map(clock_time))
        });
        let mut seeked = segment.is_none();

        let fakesink = pipeline
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .by_name("faked")
            .unwrap();
        fakesink.set_property("qos", false);
        fakesink.set_property("sync", false);

        let bus = pipeline
            .bus()
            .expect("Pipeline without bus. Shouldn't happen!");

        debug!("Adding bus watch");
        let bus_watch = bus
            .add_watch_local(clone!(
                #[weak(rename_to = this)]
                self,
                #[weak]
                pipeline,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move |_, msg| {
                    use gst::MessageView;

                    match msg.view() {
                        MessageView::AsyncDone(..) if !seeked => {
                            seeked = true;
                            let (start, end) = segment.unwrap();
                            let stop_type = if end.is_some() {
                                gst::SeekType::Set
                            } else {
                                gst::SeekType::None
                            };
                            let seek = pipeline.seek(
                                1.0,
                                gst::SeekFlags::FLUSH | gst::SeekFlags::ACCURATE,
                                gst::SeekType::Set,
                                Some(start),
                                stop_type,
                                end,
                            );
                            let playing =
                                seek.is_ok() && pipeline.set_state(gst::State::Playing).is_ok();
                            if !playing {
                                warn!("Unable to generate the waveform of the track");
                                pipeline
                                    .set_state(gst::State::Null)
                                    .expect("Unable to set 'null' state");
                                this.imp().pipeline.replace(None);
                                this.finish_peaks(false);
                                return glib::ControlFlow::Break;
                            }
                        }
                        MessageView::Eos(..) => {
                            debug!("End of waveform stream");
                            pipeline
                                .set_state(gst::State::Null)
                                .expect("Unable to set 'null' state");
                            // We're done
                            this.imp().pipeline.replace(None);
                            this.finish_peaks(true);
                            return glib::ControlFlow::Break;
                        }
                        MessageView::Error(err) => {
                            warn!("Pipeline error: {err:?}");
                            pipeline
                                .set_state(gst::State::Null)
                                .expect("Unable to set 'null' state");
                            this.imp().pipeline.replace(None);
                            this.finish_peaks(false);
                            return glib::ControlFlow::Break;
                        }
                        MessageView::Element(element) => {
                            // Until the seek, from the start of the file
                            if let Some(s) = element.structure()
                                && s.has_name("level")
                                && seeked
                            {
                                let peaks_array = s.get::<&glib::ValueArray>("peak").unwrap();
                                let v1 = peaks_array[0].get::<f64>().unwrap();
                                let v2 = peaks_array[1].get::<f64>().unwrap();
                                // Normalize peaks between 0 and 1
                                let peak1 = f64::powf(10.0, v1 / 20.0);
                                let peak2 = f64::powf(10.0, v2 / 20.0);
                                let imp = this.imp();
                                if let Some(ref mut peaks) = *imp.peaks.borrow_mut() {
                                    let mut envelope = imp.envelope.get();
                                    push_peak(peaks, &mut envelope, (peak1, peak2));
                                    imp.envelope.set(envelope);
                                }
                            }
                        }
                        _ => (),
                    }

                    glib::ControlFlow::Continue
                }
            ))
            .expect("failed to add bus watch");

        let state = if segment.is_some() {
            gst::State::Paused
        } else {
            gst::State::Playing
        };
        match pipeline.set_state(state) {
            Ok(_) => {
                self.imp().pipeline.replace(Some((pipeline, bus_watch)));
            }
            Err(err) => {
                warn!("Unable to generate the waveform: {err}");
                pipeline
                    .set_state(gst::State::Null)
                    .expect("Pipeline reset failed");
                self.clear_peaks();
            }
        }
    }
}

// The video of a WebM file isn't shown, and decoding it made its waveform
// many times slower, so the decoders of videos are skipped. The type of
// what the signal returns is the playback plugin's, which has no binding
fn skip_video_decoders(uridecodebin: &gst::Element) {
    let Some(results) =
        glib::Type::from_name("GstAutoplugSelectResult").and_then(glib::EnumClass::with_type)
    else {
        return;
    };
    uridecodebin.connect("autoplug-select", false, move |values| {
        let video_decoder = values
            .get(3)
            .and_then(|value| value.get::<gst::ElementFactory>().ok())
            .is_some_and(|factory| {
                let klass = factory
                    .metadata(gst::ELEMENT_METADATA_KLASS)
                    .unwrap_or_default();
                klass.contains("Decoder") && klass.contains("Video")
            });
        results.to_value_by_nick(if video_decoder { "skip" } else { "try" })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_round_trip() {
        let peaks = vec![(0.0, 1.0), (0.5, 0.25), (0.012_345, 0.987_654)];
        let decoded = decode_peaks(&encode_peaks(&peaks)).unwrap();
        assert_eq!(decoded.len(), peaks.len());
        for ((a, b), (c, d)) in peaks.iter().zip(&decoded) {
            assert!(
                (a - c).abs() < 1e-4 && (b - d).abs() < 1e-4,
                "{peaks:?} {decoded:?}"
            );
        }
        // Peaks over full scale, from floating-point audio, are capped
        assert_eq!(
            decode_peaks(&encode_peaks(&[(1.5, -0.1)])),
            Some(vec![(1.0, 0.0)])
        );
    }

    // A track of any length keeps a waveform of its shape, of no more than
    // `MAX_PEAKS`, each of which stands for as much of the track
    #[test]
    fn the_peaks_of_a_long_track_are_merged() {
        let mut peaks = Vec::new();
        let mut envelope = Envelope::default();
        for _ in 0..MAX_PEAKS {
            push_peak(&mut peaks, &mut envelope, (0.1, 0.1));
        }
        assert_eq!(peaks.len(), MAX_PEAKS);
        assert_eq!(envelope, Envelope { span: 1, filled: 1 });

        // One more makes each two one, with the louder of them, and takes
        // the place of two
        peaks[1] = (0.5, 0.2);
        push_peak(&mut peaks, &mut envelope, (0.3, 0.4));
        assert_eq!(peaks.len(), MAX_PEAKS / 2 + 1);
        assert_eq!(peaks[0], (0.5, 0.2));
        push_peak(&mut peaks, &mut envelope, (0.6, 0.1));
        assert_eq!(peaks.len(), MAX_PEAKS / 2 + 1);
        assert_eq!(peaks.last(), Some(&(0.6, 0.4)));
        push_peak(&mut peaks, &mut envelope, (0.0, 0.0));
        assert_eq!(peaks.len(), MAX_PEAKS / 2 + 2);

        // Weeks of levels
        for i in 0..20 * MAX_PEAKS {
            let level = if i == 7 * MAX_PEAKS { 1.0 } else { 0.1 };
            push_peak(&mut peaks, &mut envelope, (level, 0.1));
        }
        assert!(peaks.len() <= MAX_PEAKS);
        assert!(peaks.len() > MAX_PEAKS / 2);
        assert_eq!(peaks.iter().filter(|peak| peak.0 == 1.0).count(), 1);

        // A cache of more isn't read
        let more = vec![(0.1, 0.1); MAX_PEAKS + 1];
        assert_eq!(decode_peaks(&encode_peaks(&more)), None);
        let most = vec![(0.0, 1.0); MAX_PEAKS];
        assert_eq!(decode_peaks(&encode_peaks(&most)), Some(most));
    }

    #[test]
    fn other_files_are_not_peaks() {
        assert_eq!(decode_peaks(b"[[0.1,0.2]]"), None);
        assert_eq!(decode_peaks(b"DSMW\x02"), None);
        // Cut off in the middle of a pair
        let mut bytes = encode_peaks(&[(0.5, 0.5)]);
        bytes.pop();
        assert_eq!(decode_peaks(&bytes), None);
        assert_eq!(decode_peaks(&encode_peaks(&[])), Some(Vec::new()));
    }

    // Runs a pipeline to its end; false if an element is missing
    fn run(pipeline: &gst::Element) -> bool {
        pipeline.set_state(gst::State::Playing).unwrap();
        let done = pipeline.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(20),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null).unwrap();
        done.is_some_and(|message| message.type_() == gst::MessageType::Eos)
    }

    #[test]
    fn the_video_of_a_file_is_not_decoded_for_its_waveform() {
        gst::init().unwrap();
        let dir = glib::mkdtemp(std::env::temp_dir().join("dismas-waveform-XXXXXX")).unwrap();
        let path = dir.join("video.webm");
        // vp8enc and webmmux come with the good plugins, opusenc with base
        let Ok(writer) = gst::parse::launch(&format!(
            "audiotestsrc num-buffers=10 samplesperbuffer=4800 ! audioconvert ! opusenc ! mux. \
             videotestsrc num-buffers=10 ! vp8enc ! webmmux name=mux \
             ! filesink location=\"{}\"",
            path.display()
        )) else {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        };
        if !run(&writer) {
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let pipeline = gst::parse::launch(
            "uridecodebin name=uridecodebin ! audioconvert ! level name=level ! fakesink",
        )
        .unwrap();
        let bin = pipeline.downcast_ref::<gst::Bin>().unwrap();
        let uridecodebin = bin.by_name("uridecodebin").unwrap();
        uridecodebin.set_property("uri", glib::filename_to_uri(&path, None).unwrap().as_str());
        skip_video_decoders(&uridecodebin);
        // The audio is decoded to its end, and no video decoder is made
        let decoders = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        bin.connect_deep_element_added({
            let decoders = decoders.clone();
            move |_, _, element| {
                if let Some(factory) = element.factory() {
                    let klass = factory
                        .metadata(gst::ELEMENT_METADATA_KLASS)
                        .unwrap_or_default();
                    if klass.contains("Decoder") {
                        decoders.lock().unwrap().push(klass.to_string());
                    }
                }
            }
        });
        assert!(run(&pipeline));
        let decoders = decoders.lock().unwrap();
        assert!(
            decoders.iter().any(|klass| klass.contains("Audio")),
            "{decoders:?}"
        );
        assert!(
            !decoders.iter().any(|klass| klass.contains("Video")),
            "{decoders:?}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
