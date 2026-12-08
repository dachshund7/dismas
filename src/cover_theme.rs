// SPDX-FileCopyrightText: 2026  John Hamilton
// SPDX-License-Identifier: GPL-3.0-or-later

//! The colors of "Match Cover Art"
//!
//! The colors of a cover are found once, on the thread that loads it
//! (`CoverTheme::from_samples`): its pixels are grouped by color in OKLab,
//! where distances follow how different colors look, and the groups make
//! three roles: the main color of the cover (`primary`), a second one for
//! depth (`secondary`), and the accent color. A cover with no color that
//! isn't gray has none of them, and keeps the system's colors.
//!
//! The colors of the window are made from those, for each color scheme,
//! on the main thread (`ResolvedTheme::for_scheme`): the cover only gives
//! the hue and some of the chroma, at lightnesses fixed for each surface,
//! so that text keeps its contrast whatever the cover. Each one is made in
//! sRGB's gamut at its own lightness and hue, rather than clipped by the
//! stylesheet, which clipped some hues much more than others.

use gtk::gdk;

// Colors less chromatic than this, in OKLCH, look gray: they make none of
// the roles, and a cover with only such colors keeps the system's colors
const MIN_CHROMA: f32 = 0.04;

// How much the share of the cover counts against the chroma, in choosing
// the accent color: a color that covers a sixteenth as much of the cover as
// another has to be twice as chromatic to win over it. Tuned on the covers
// of a library with `print_palettes` (`audio/cover_cache.rs`): above 0.25,
// a main color that's nearly gray won over a vivid title
const ACCENT_SHARE_WEIGHT: f32 = 0.25;

// The main color is the one of a large part of the cover, so its share
// counts more than the accent's, and it has to cover at least this much of
// the cover: a black and white photo with a small red detail has none, and
// keeps the window's own colors, though the detail can make the accent
const PRIMARY_SHARE_WEIGHT: f32 = 0.55;
const PRIMARY_MIN_SHARE: f32 = 0.08;

// Pixels whose channels are all above this are the white of the paper,
// which the groups leave out, as color-thief left it out of the palettes
// the accent color's weights were tuned on. It still counts as part of the
// cover for the shares the main and second colors need, or a white cover
// with black type and a small red logo would have a red window
const WHITE: u8 = 250;

// The second color is of another hue, at least this far from the main
// one's, in degrees, and covers some of the cover too. Without one, it's
// made from the main color, a little further round the hue circle and a
// little less chromatic, so the glow still changes across the window
// without a hue that isn't on the cover
const SECONDARY_SHARE_WEIGHT: f32 = 0.4;
const SECONDARY_MIN_SHARE: f32 = 0.06;
const SECONDARY_MIN_HUE_DISTANCE: f32 = 40.0;
const ANALOGOUS_HUE_SHIFT: f32 = 25.0;
const ANALOGOUS_CHROMA: f32 = 0.8;

// k-means splits a large region of one hue into groups by lightness, which
// share its pixels between them, so that a smaller one of another hue wins
// over each. Groups this close in OKLab, or this close in hue with chroma
// as close as this ratio, are merged before the roles are chosen. Tuned
// with `print_palettes`
const MERGE_DISTANCE: f32 = 0.06;
const MERGE_HUE_DISTANCE: f32 = 20.0;
const MERGE_CHROMA_RATIO: f32 = 0.6;

// The groups the pixels are sorted in, and the most passes to sort them
const CLUSTERS: usize = 6;
const MAX_ITERATIONS: usize = 12;

// The first centers of the groups are picked at random, but with the same
// numbers each time, so that a cover always has the same colors
const SEED: u64 = 0x5eed_c0de_d15a_a5e5;

// How many times the range of chroma is halved in finding the most that
// sRGB can show; 12 times leave it within 0.0001
const GAMUT_STEPS: usize = 12;

// How far past sRGB's 0 and 1 a color can be, from the rounding of the
// conversions, and still count as in it
const GAMUT_EPSILON: f32 = 1e-4;

// A share of the most chroma sRGB can show at each lightness and hue: the
// colors at its very edge look neon
const GAMUT_MARGIN: f32 = 0.85;

// How vivid a color of the cover is, from how much of the chroma available
// at its lightness and hue it has (`relative_chroma`): below the first, the
// window's colors are gray, above the second, as chromatic as they get.
// Measured so, a deep navy or burgundy, whose chroma is small, isn't made
// gray, and a muted sepia stays muted. Tuned with `print_palettes`
const VIBRANCY_START: f32 = 0.15;
const VIBRANCY_END: f32 = 0.6;

// A main color less vivid than this tints the window too little to see: a
// chroma under 0.004 on the light window and 0.015 on its glow, which look
// gray, and a little darker than the system's. A cover whose main color is
// that muted keeps the window's own colors instead, and its accent color
const MIN_VIBRANCY: f32 = 0.2;

// The accent color's background, which white text and icons are on: at
// this lightness, white has at least 4.72:1 against it on every hue, the
// least on greens, and yellows are a dark gold, #886b00 at hue 90
const ACCENT_BG_LIGHTNESS: f32 = 0.54;
const ACCENT_MIN_CHROMA: f32 = 0.10;
const ACCENT_MAX_CHROMA: f32 = 0.16;

// The contrast the accent color of text has against the surface it has the
// least against, WCAG AA, and a little more, so that rounding the color to
// 8 bits doesn't take it below
const ACCENT_CONTRAST: f32 = 4.5;
const ACCENT_CONTRAST_MARGIN: f32 = 0.05;

// The accent color of text in the dark scheme is at least this light, as
// libadwaita's own is: with only the contrast it needs, about 0.69, the
// focus rings and the played part of the waveform, drawn in it too, would
// be dimmer than the system's
const DARK_ACCENT_MIN_LIGHTNESS: f32 = 0.85;

// A color in OKLab: its lightness, from 0 to 1, and how green or red (a)
// and how blue or yellow (b) it is
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Oklab {
    pub(crate) l: f32,
    pub(crate) a: f32,
    pub(crate) b: f32,
}

// The same in polar form: lightness, chroma (the distance from gray) and
// hue, in degrees
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Oklch {
    pub(crate) l: f32,
    pub(crate) c: f32,
    pub(crate) h: f32,
}

impl Oklab {
    pub(crate) fn from_linear([r, g, b]: [f32; 3]) -> Self {
        let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
        let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
        let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
        Oklab {
            l: 0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
            a: 1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
            b: 0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
        }
    }

    // In linear sRGB, out of 0..1 where sRGB can't show it
    pub(crate) fn to_linear(self) -> [f32; 3] {
        let l = (self.l + 0.396_337_78 * self.a + 0.215_803_76 * self.b).powi(3);
        let m = (self.l - 0.105_561_346 * self.a - 0.063_854_17 * self.b).powi(3);
        let s = (self.l - 0.089_484_18 * self.a - 1.291_485_5 * self.b).powi(3);
        [
            4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
            -1.268_438 * l + 2.609_757_4 * m - 0.341_319_4 * s,
            -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
        ]
    }

    pub(crate) fn from_srgb(rgb: [f32; 3]) -> Self {
        Self::from_linear(rgb.map(srgb_to_linear))
    }

    pub(crate) fn lch(self) -> Oklch {
        // In f64: f32's atan2 calls glibc's atan2f, which glibc 2.43 gave a
        // new symbol version, so a build on it would need glibc 2.43, newer
        // than the tarball allows (MAX_GLIBC in build-aux/make-tarball.sh)
        let h = f64::from(self.b).atan2(f64::from(self.a)).to_degrees() as f32;
        Oklch {
            l: self.l,
            c: self.a.hypot(self.b),
            h: if h < 0.0 { h + 360.0 } else { h },
        }
    }

    // The distance between two colors, ΔE in OKLab
    pub(crate) fn distance(self, other: Oklab) -> f32 {
        self.distance_squared(other).sqrt()
    }

    fn distance_squared(self, other: Oklab) -> f32 {
        (self.l - other.l).powi(2) + (self.a - other.a).powi(2) + (self.b - other.b).powi(2)
    }
}

impl Oklch {
    pub(crate) fn lab(self) -> Oklab {
        let (sin, cos) = self.h.to_radians().sin_cos();
        Oklab {
            l: self.l,
            a: self.c * cos,
            b: self.c * sin,
        }
    }

    #[cfg(test)]
    pub(crate) fn from_srgb(rgb: [f32; 3]) -> Self {
        Oklab::from_srgb(rgb).lch()
    }

    #[cfg(test)]
    pub(crate) fn from_rgba(color: &gdk::RGBA) -> Self {
        Self::from_srgb(rgb(color))
    }

    // Whether sRGB can show the color
    pub(crate) fn in_gamut(self) -> bool {
        self.lab()
            .to_linear()
            .iter()
            .all(|&c| (-GAMUT_EPSILON..=1.0 + GAMUT_EPSILON).contains(&c))
    }

    // In sRGB, clamped to 0..1, which only changes colors past its edge
    pub(crate) fn srgb(self) -> [f32; 3] {
        self.lab()
            .to_linear()
            .map(|c| linear_to_srgb(c.clamp(0.0, 1.0)))
    }

    pub(crate) fn rgba(self, alpha: f32) -> gdk::RGBA {
        let [r, g, b] = self.srgb();
        gdk::RGBA::new(r, g, b, alpha)
    }
}

pub(crate) fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

pub(crate) fn linear_to_srgb(c: f32) -> f32 {
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

pub(crate) fn rgb(color: &gdk::RGBA) -> [f32; 3] {
    [color.red(), color.green(), color.blue()]
}

// The most chroma that sRGB can show at a lightness and a hue, found by
// halving the range; sRGB's most chromatic color, its blue, has 0.313
pub(crate) fn max_srgb_chroma(l: f32, h: f32) -> f32 {
    if !(0.0..=1.0).contains(&l) {
        return 0.0;
    }
    let (mut lo, mut hi) = (0.0_f32, 0.4_f32);
    for _ in 0..GAMUT_STEPS {
        let mid = (lo + hi) / 2.0;
        if (Oklch { l, c: mid, h }).in_gamut() {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    lo
}

// How much of the chroma that sRGB can show at its lightness and hue a
// color has, from 0 to 1
pub(crate) fn relative_chroma(color: Oklch) -> f32 {
    let max = max_srgb_chroma(color.l, color.h);
    if max <= f32::EPSILON {
        return 0.0;
    }
    (color.c / max).min(1.0)
}

// The relative luminance of an sRGB color, as WCAG 2.1 has it
pub(crate) fn luminance(rgb: [f32; 3]) -> f32 {
    let [r, g, b] = rgb.map(srgb_to_linear);
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

// The contrast ratio of two sRGB colors, as WCAG 2.1 has it, from 1 to 21
pub(crate) fn contrast_ratio(fg: [f32; 3], bg: [f32; 3]) -> f32 {
    let (fg, bg) = (luminance(fg), luminance(bg));
    (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05)
}

// A translucent color over another, blended in sRGB as GTK draws them, so
// that the contrast of text in Adwaita's translucent colors can be measured
#[cfg(test)]
pub(crate) fn blend(fg: [f32; 3], alpha: f32, bg: [f32; 3]) -> [f32; 3] {
    [0, 1, 2].map(|i| fg[i] * alpha + bg[i] * (1.0 - alpha))
}

// The distance between two hues, in degrees, the short way round
pub(crate) fn hue_distance(a: f32, b: f32) -> f32 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

fn smoothstep(start: f32, end: f32, x: f32) -> f32 {
    let t = ((x - start) / (end - start)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

// A group of the pixels of a cover: their average color, and the share of
// the pixels it has
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Cluster {
    pub(crate) color: Oklab,
    pub(crate) share: f32,
}

impl Cluster {
    fn lch(&self) -> Oklch {
        self.color.lch()
    }

    fn is_chromatic(&self) -> bool {
        self.lch().c >= MIN_CHROMA
    }
}

// A small random number generator, SplitMix64, so that the groups don't
// depend on another crate's choice of numbers
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    // From 0 up to 1
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }
}

// The pixels of a cover, sorted in groups of colors by k-means, in OKLab;
// the first centers are picked by k-means++, each the farther from the
// others the likelier, so that a small region of another color still gets
// one. It takes a few milliseconds for the most pixels `CoverImage::samples`
// reads
pub(crate) fn kmeans(samples: &[Oklab]) -> Vec<Cluster> {
    let n = samples.len();
    if n == 0 {
        return Vec::new();
    }

    let mut rng = SplitMix64(SEED);
    let mut centers = vec![samples[(rng.next() % n as u64) as usize]];
    let mut nearest: Vec<f32> = samples
        .iter()
        .map(|s| s.distance_squared(centers[0]))
        .collect();
    while centers.len() < CLUSTERS {
        let total: f64 = nearest.iter().map(|&d| f64::from(d)).sum();
        // Every pixel is the color of a center already
        if total <= 1e-12 {
            break;
        }
        let target = rng.unit() * total;
        let mut sum = 0.0;
        let pick = nearest
            .iter()
            .position(|&d| {
                sum += f64::from(d);
                sum > target
            })
            .unwrap_or(n - 1);
        let center = samples[pick];
        centers.push(center);
        for (d, sample) in nearest.iter_mut().zip(samples) {
            *d = d.min(sample.distance_squared(center));
        }
    }

    let closest = |sample: &Oklab, centers: &[Oklab]| {
        centers
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                sample
                    .distance_squared(**a)
                    .total_cmp(&sample.distance_squared(**b))
            })
            .map_or(0, |(i, _)| i)
    };
    let mut assignments = vec![usize::MAX; n];
    for _ in 0..MAX_ITERATIONS {
        let mut changed = false;
        for (assigned, sample) in assignments.iter_mut().zip(samples) {
            let i = closest(sample, &centers);
            if *assigned != i {
                *assigned = i;
                changed = true;
            }
        }
        if !changed {
            break;
        }
        // A center without pixels stays where it is
        for (i, center) in centers.iter_mut().enumerate() {
            if let Some(mean) = mean_of(samples, &assignments, i) {
                *center = mean.0;
            }
        }
    }

    (0..centers.len())
        .filter_map(|i| mean_of(samples, &assignments, i))
        .map(|(color, count)| Cluster {
            color,
            share: count as f32 / n as f32,
        })
        .collect()
}

// The average color of the pixels in a group, and how many it has
fn mean_of(samples: &[Oklab], assignments: &[usize], cluster: usize) -> Option<(Oklab, usize)> {
    let (mut sum, mut count) = ([0.0_f64; 3], 0);
    for (sample, _) in samples
        .iter()
        .zip(assignments)
        .filter(|(_, assigned)| **assigned == cluster)
    {
        sum[0] += f64::from(sample.l);
        sum[1] += f64::from(sample.a);
        sum[2] += f64::from(sample.b);
        count += 1;
    }
    let n = count as f64;
    (count > 0).then(|| {
        (
            Oklab {
                l: (sum[0] / n) as f32,
                a: (sum[1] / n) as f32,
                b: (sum[2] / n) as f32,
            },
            count,
        )
    })
}

// Whether two groups are one region of the cover, split by k-means
fn same_region(a: &Cluster, b: &Cluster) -> bool {
    if !a.is_chromatic() || !b.is_chromatic() {
        return false;
    }
    let (lch_a, lch_b) = (a.lch(), b.lch());
    a.color.distance(b.color) < MERGE_DISTANCE
        || (hue_distance(lch_a.h, lch_b.h) <= MERGE_HUE_DISTANCE
            && lch_a.c.min(lch_b.c) >= MERGE_CHROMA_RATIO * lch_a.c.max(lch_b.c))
}

// Merges the groups of the same region, the closest first, adding up their
// shares and averaging their colors by them
pub(crate) fn merge(mut clusters: Vec<Cluster>) -> Vec<Cluster> {
    loop {
        let mut closest: Option<(usize, usize, f32)> = None;
        for i in 0..clusters.len() {
            for j in i + 1..clusters.len() {
                if !same_region(&clusters[i], &clusters[j]) {
                    continue;
                }
                let distance = clusters[i].color.distance(clusters[j].color);
                if closest.is_none_or(|(_, _, d)| distance < d) {
                    closest = Some((i, j, distance));
                }
            }
        }
        let Some((i, j, _)) = closest else {
            return clusters;
        };

        let b = clusters.remove(j);
        let a = &mut clusters[i];
        let share = a.share + b.share;
        if share > 0.0 {
            let (wa, wb) = (a.share / share, b.share / share);
            a.color = Oklab {
                l: a.color.l * wa + b.color.l * wb,
                a: a.color.a * wa + b.color.a * wb,
                b: a.color.b * wa + b.color.b * wb,
            };
        }
        a.share = share;
    }
}

// The colors of a cover that "Match Cover Art" takes, see the top of the
// file; all of them are `None` for a cover that's only grays
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct CoverTheme {
    // The main color of the cover, which the window is tinted with
    pub(crate) primary: Option<Oklch>,
    // A second color, of another hue of the cover, or a neighbor of the
    // main one, for the glow at the other side of the player
    pub(crate) secondary: Option<Oklch>,
    // The color the accent color is made from: the most chromatic one, with
    // the chroma of each color counting less the less of the cover it
    // covers, so that a small detail, like a red streak on a purple
    // painting, only wins when it's much more chromatic
    pub(crate) accent: Option<Oklch>,
}

impl CoverTheme {
    // The colors of a cover, from its pixels, as `CoverImage::samples`
    // reads them
    pub(crate) fn from_samples(samples: &[[u8; 3]]) -> Self {
        let (clusters, coverage) = clusters_of(samples);
        Self::from_clusters(&clusters, coverage)
    }

    // The roles of the groups of colors of a cover, merged already, which
    // cover `coverage` of it, the rest being white
    pub(crate) fn from_clusters(clusters: &[Cluster], coverage: f32) -> Self {
        // The most chromatic candidate, with the chroma of each counting
        // less the less of the cover it covers
        fn best<'a>(
            candidates: impl Iterator<Item = &'a (Oklch, f32)>,
            share_weight: f32,
        ) -> Option<Oklch> {
            candidates
                .map(|(color, share)| (color.c * share.powf(share_weight), *color))
                .max_by(|(a, _), (b, _)| a.total_cmp(b))
                .map(|(_, color)| color)
        }

        let chromatic: Vec<(Oklch, f32)> = clusters
            .iter()
            .filter(|cluster| cluster.is_chromatic())
            .map(|cluster| (cluster.lch(), cluster.share))
            .collect();
        let accent = best(chromatic.iter(), ACCENT_SHARE_WEIGHT);
        let primary = best(
            chromatic
                .iter()
                .filter(|(_, share)| share * coverage >= PRIMARY_MIN_SHARE),
            PRIMARY_SHARE_WEIGHT,
        )
        .filter(|primary| vibrancy(*primary) >= MIN_VIBRANCY);
        let secondary = primary.map(|primary| {
            best(
                chromatic.iter().filter(|(color, share)| {
                    share * coverage >= SECONDARY_MIN_SHARE
                        && hue_distance(color.h, primary.h) >= SECONDARY_MIN_HUE_DISTANCE
                }),
                SECONDARY_SHARE_WEIGHT,
            )
            .unwrap_or(Oklch {
                l: primary.l,
                c: primary.c * ANALOGOUS_CHROMA,
                h: (primary.h + ANALOGOUS_HUE_SHIFT).rem_euclid(360.0),
            })
        });

        CoverTheme {
            primary,
            secondary,
            accent,
        }
    }

    // The colors of the glow behind the cover on the player, in each color
    // scheme, if the cover has a main color
    pub(crate) fn stage_colors(&self) -> Option<StageColors> {
        let light = ResolvedTheme::for_scheme(self, false).surfaces?;
        let dark = ResolvedTheme::for_scheme(self, true).surfaces?;
        Some(StageColors {
            light: light.stage,
            dark: dark.stage,
        })
    }
}

// The groups of colors of a cover's pixels but the white ones, merged, and
// the share of the pixels that aren't white
pub(crate) fn clusters_of(samples: &[[u8; 3]]) -> (Vec<Cluster>, f32) {
    let lab: Vec<Oklab> = samples
        .iter()
        .filter(|pixel| pixel.iter().any(|&c| c <= WHITE))
        .map(|pixel| Oklab::from_srgb(pixel.map(|c| f32::from(c) / 255.0)))
        .collect();
    let coverage = if samples.is_empty() {
        0.0
    } else {
        lab.len() as f32 / samples.len() as f32
    };
    (merge(kmeans(&lab)), coverage)
}

// The glow behind the cover on the player: the main color, and the second
// one, in each color scheme
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct StageColors {
    pub(crate) light: [gdk::RGBA; 2],
    pub(crate) dark: [gdk::RGBA; 2],
}

// The lightness of a surface, and the most chroma it takes
#[derive(Clone, Copy, Debug)]
struct Target {
    l: f32,
    cap: f32,
}

// The surfaces of a color scheme. The contrast of the text is that of
// Adwaita's colors, at the hue with the least, with Adwaita's own in
// brackets; the dimmed text is at 55%
struct Scheme {
    // The window. Light: 11.46:1 for the text, 3.17:1 dimmed. Dark: 17.39:1
    // and 6.00:1
    base: Target,
    // The glow behind the cover, the surface with the least contrast.
    // Light: 9.84:1, 3.05:1 dimmed (12.22:1 and 3.21:1). Dark: 12.27:1,
    // 4.82:1 dimmed (15.85:1 and 5.75:1)
    glow: Target,
    // The second glow, toward the other corner, lighter in the light scheme
    // and darker in the dark one than the first
    secondary_glow: Target,
    sidebar: Target,
    // The sidebar while the window isn't focused, between it and the window
    sidebar_backdrop: Target,
    // The cards, over the window, and how much of the window shows through
    card: Target,
    card_alpha: f32,
    // The shadow of the cover, and the line between the sidebar and the
    // player, in a dark shade of the cover's hue
    shadow: Target,
    shadow_alpha: f32,
    border_alpha: f32,
}

// Adwaita's text, and how much of it is drawn over the surface: rgb(0 0 6 /
// 80%) in the light scheme, and white in the dark one
#[cfg(test)]
pub(crate) fn adwaita_text(dark: bool) -> ([f32; 3], f32) {
    if dark {
        ([1.0; 3], 1.0)
    } else {
        ([0.0, 0.0, 6.0 / 255.0], 0.8)
    }
}

const LIGHT: Scheme = Scheme {
    base: Target {
        l: 0.955,
        cap: 0.018,
    },
    glow: Target {
        l: 0.89,
        cap: 0.070,
    },
    secondary_glow: Target {
        l: 0.915,
        cap: 0.050,
    },
    sidebar: Target {
        l: 0.925,
        cap: 0.024,
    },
    sidebar_backdrop: Target {
        l: 0.94,
        cap: 0.021,
    },
    card: Target {
        l: 0.985,
        cap: 0.012,
    },
    card_alpha: 0.72,
    shadow: Target { l: 0.18, cap: 0.05 },
    shadow_alpha: 0.28,
    border_alpha: 0.10,
};

const DARK: Scheme = Scheme {
    base: Target {
        l: 0.215,
        cap: 0.025,
    },
    glow: Target {
        l: 0.32,
        cap: 0.095,
    },
    secondary_glow: Target {
        l: 0.27,
        cap: 0.065,
    },
    sidebar: Target {
        l: 0.25,
        cap: 0.028,
    },
    sidebar_backdrop: Target {
        l: 0.2325,
        cap: 0.0265,
    },
    card: Target { l: 0.32, cap: 0.03 },
    card_alpha: 0.42,
    shadow: Target { l: 0.08, cap: 0.04 },
    shadow_alpha: 0.55,
    border_alpha: 0.28,
};

// The window's surfaces, made from the cover's main and second colors
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Surfaces {
    pub(crate) base: gdk::RGBA,
    pub(crate) sidebar: gdk::RGBA,
    pub(crate) sidebar_backdrop: gdk::RGBA,
    pub(crate) sidebar_border: gdk::RGBA,
    pub(crate) card: gdk::RGBA,
    pub(crate) shadow: gdk::RGBA,
    // The glow behind the cover, of the main color, and the one at the
    // other corner, of the second color
    pub(crate) stage: [gdk::RGBA; 2],
}

// The accent colors made from the cover's accent color
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct AccentColors {
    // The background of buttons, with white icons and text on it
    pub(crate) bg: gdk::RGBA,
    pub(crate) fg: gdk::RGBA,
    // The accent color of text, focus rings and the played waveform, on
    // the window's surfaces
    pub(crate) standalone: gdk::RGBA,
}

// The colors of a cover for one color scheme
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ResolvedTheme {
    // With a main color
    pub(crate) surfaces: Option<Surfaces>,
    // With an accent color
    pub(crate) accent: Option<AccentColors>,
}

impl ResolvedTheme {
    pub(crate) fn for_scheme(theme: &CoverTheme, dark: bool) -> Self {
        let scheme = if dark { &DARK } else { &LIGHT };
        // `from_clusters()` gives a secondary color with every primary one
        let surfaces = theme
            .primary
            .zip(theme.secondary)
            .map(|(primary, secondary)| {
                let tint =
                    |source: Oklch, target: Target, alpha: f32| surface(source, target).rgba(alpha);
                Surfaces {
                    base: tint(primary, scheme.base, 1.0),
                    sidebar: tint(primary, scheme.sidebar, 1.0),
                    sidebar_backdrop: tint(primary, scheme.sidebar_backdrop, 1.0),
                    sidebar_border: tint(primary, scheme.shadow, scheme.border_alpha),
                    card: tint(primary, scheme.card, scheme.card_alpha),
                    shadow: tint(primary, scheme.shadow, scheme.shadow_alpha),
                    stage: [
                        tint(primary, scheme.glow, 1.0),
                        tint(secondary, scheme.secondary_glow, 1.0),
                    ],
                }
            });

        let accent = theme.accent.map(|accent| {
            let h = accent.h;
            let c = accent.c.clamp(ACCENT_MIN_CHROMA, ACCENT_MAX_CHROMA);
            let bg = Oklch {
                l: ACCENT_BG_LIGHTNESS,
                c: c.min(max_srgb_chroma(ACCENT_BG_LIGHTNESS, h)),
                h,
            };
            // Against the glow, or a gray as light, as the surfaces are the
            // system's without a main color, which have more contrast
            let against = surfaces.map_or_else(
                || {
                    Oklch {
                        l: scheme.glow.l,
                        c: 0.0,
                        h: 0.0,
                    }
                    .srgb()
                },
                |surfaces| rgb(&surfaces.stage[0]),
            );
            AccentColors {
                bg: bg.rgba(1.0),
                fg: gdk::RGBA::WHITE,
                standalone: standalone_accent(c, h, against, dark).rgba(1.0),
            }
        });

        ResolvedTheme { surfaces, accent }
    }

    // The colors by the names the stylesheet has them by (`COLOR_NAMES`)
    fn colors(&self) -> Vec<(&'static str, gdk::RGBA)> {
        let mut colors = Vec::new();
        if let Some(surfaces) = &self.surfaces {
            colors.extend([
                ("base", surfaces.base),
                ("sidebar-bg", surfaces.sidebar),
                ("sidebar-backdrop", surfaces.sidebar_backdrop),
                ("sidebar-border", surfaces.sidebar_border),
                ("card-bg", surfaces.card),
                ("shadow", surfaces.shadow),
                // The background of a cover with transparency, and the glow
                // at the top of the track information
                ("backing-0", surfaces.stage[0]),
                ("backing-1", surfaces.stage[1]),
                ("dialog-glow", surfaces.stage[0]),
            ]);
        }
        if let Some(accent) = &self.accent {
            colors.extend([
                ("accent-bg", accent.bg),
                ("accent-fg", accent.fg),
                ("accent", accent.standalone),
            ]);
        }
        colors
    }
}

// The names of the colors of the stylesheet, each `--cover-<name>`
#[cfg(test)]
const COLOR_NAMES: [&str; 12] = [
    "base",
    "sidebar-bg",
    "sidebar-backdrop",
    "sidebar-border",
    "card-bg",
    "shadow",
    "backing-0",
    "backing-1",
    "dialog-glow",
    "accent-bg",
    "accent-fg",
    "accent",
];

// How vivid a color of the cover is, from 0, gray, to 1, see
// `VIBRANCY_START`
fn vibrancy(color: Oklch) -> f32 {
    smoothstep(VIBRANCY_START, VIBRANCY_END, relative_chroma(color))
}

// A surface of the cover's hue: its chroma is the target's, or less where
// sRGB can't show as much, and less the less vivid the cover's color is
fn surface(source: Oklch, target: Target) -> Oklch {
    let c = vibrancy(source)
        * target
            .cap
            .min(GAMUT_MARGIN * max_srgb_chroma(target.l, source.h));
    Oklch {
        l: target.l,
        c,
        h: source.h,
    }
}

// The accent color of text: as light as it can be with enough contrast
// against `against` in the light scheme, and as dark as it can be in the
// dark one, but no darker than `DARK_ACCENT_MIN_LIGHTNESS`, both at most as
// chromatic as the accent's background
fn standalone_accent(c: f32, h: f32, against: [f32; 3], dark: bool) -> Oklch {
    let color = |l: f32| Oklch {
        l,
        c: c.min(max_srgb_chroma(l, h)),
        h,
    };
    let enough = |l: f32| {
        contrast_ratio(color(l).srgb(), against) >= ACCENT_CONTRAST + ACCENT_CONTRAST_MARGIN
    };
    // `good` has the contrast, `bad` may not
    let (mut good, mut bad) = if dark {
        (1.0, DARK_ACCENT_MIN_LIGHTNESS)
    } else {
        (0.0, ACCENT_BG_LIGHTNESS)
    };
    if enough(bad) {
        return color(bad);
    }
    for _ in 0..GAMUT_STEPS {
        let mid = (good + bad) / 2.0;
        if enough(mid) {
            good = mid;
        } else {
            bad = mid;
        }
    }
    color(good)
}

// The stylesheet of a cover's colors, those of both color schemes, on
// :root, each `--cover-light-<name>` and `--cover-dark-<name>`; the app's
// stylesheet makes them `--cover-<name>`, each by the scheme's, as libadwaita
// sets which scheme its media queries follow, and not those of this one,
// which follow GTK's settings. Switching between the schemes then needs
// nothing here, and the stylesheet is the same for each track of an album.
// It's empty without a color to take
pub(crate) fn stylesheet(theme: &CoverTheme) -> String {
    let mut css = String::new();
    for (scheme, dark) in [("light", false), ("dark", true)] {
        for (name, color) in ResolvedTheme::for_scheme(theme, dark).colors() {
            css.push_str(&format!("--cover-{scheme}-{name}: {color};"));
        }
    }
    if css.is_empty() {
        return css;
    }
    format!(":root {{{css}}}\n")
}

#[cfg(test)]
mod tests {
    use gtk::gdk;

    use super::*;

    fn hex(hex: u32) -> [f32; 3] {
        let [_, r, g, b] = hex.to_be_bytes();
        [r, g, b].map(|c| f32::from(c) / 255.0)
    }

    // A color as the stylesheet has it, rounded to 8 bits
    fn shown(color: &gdk::RGBA) -> [f32; 3] {
        rgb(color).map(|c| (c * 255.0).round() / 255.0)
    }

    // The roles of a palette, from its colors and the share of the cover of
    // each, as groups of the pixels of a cover
    fn roles(colors: &[(u32, f32)]) -> CoverTheme {
        let clusters: Vec<Cluster> = colors
            .iter()
            .map(|&(color, share)| Cluster {
                color: Oklab::from_srgb(hex(color)),
                share,
            })
            .collect();
        CoverTheme::from_clusters(&merge(clusters), 1.0)
    }

    // Which of the palette's colors a role is, or is nearest to, as merging
    // averages them
    fn nearest(colors: &[(u32, f32)], role: Option<Oklch>) -> Option<u32> {
        let role = role?.lab();
        colors
            .iter()
            .min_by(|(a, _), (b, _)| {
                Oklab::from_srgb(hex(*a))
                    .distance(role)
                    .total_cmp(&Oklab::from_srgb(hex(*b)).distance(role))
            })
            .map(|&(color, _)| color)
    }

    fn accent(colors: &[(u32, f32)]) -> Option<u32> {
        nearest(colors, roles(colors).accent)
    }

    fn primary(colors: &[(u32, f32)]) -> Option<u32> {
        nearest(colors, roles(colors).primary)
    }

    #[test]
    fn chroma_is_measured_in_oklch() {
        let chroma = |color| Oklch::from_srgb(hex(color)).c;
        assert!(chroma(0xffffff) < 0.001);
        assert!(chroma(0x000000) < 0.001);
        assert!(chroma(0x777777) < 0.001);
        // oklch(0.628 0.2577 29.23)
        let red = Oklch::from_srgb(hex(0xff0000));
        assert!((red.l - 0.628).abs() < 0.001);
        assert!((red.c - 0.2577).abs() < 0.001);
        assert!((red.h - 29.23).abs() < 0.05);
        // oklch(0.452 0.3132 264.05)
        let blue = Oklch::from_srgb(hex(0x0000ff));
        assert!((blue.c - 0.3132).abs() < 0.001);
        assert!((blue.h - 264.05).abs() < 0.05);
    }

    #[test]
    fn colors_go_to_oklch_and_back() {
        for color in [
            0x000000, 0xffffff, 0x2fa686, 0xae302f, 0xd3ab60, 0x0f578f, 0xff00ff,
        ] {
            let rgb = hex(color);
            let back = Oklch::from_srgb(rgb).srgb();
            for (a, b) in rgb.iter().zip(back) {
                assert!((a - b).abs() < 1e-4, "{color:06x}: {rgb:?} {back:?}");
            }
            let lab = Oklab::from_srgb(rgb);
            let again = lab.lch().lab();
            assert!(lab.distance(again) < 1e-5);
        }
        assert!((linear_to_srgb(srgb_to_linear(0.5)) - 0.5).abs() < 1e-6);
    }

    #[test]
    fn colors_at_the_most_chroma_are_in_srgb() {
        for l in (0..=20).map(|i| i as f32 / 20.0) {
            for h in (0..360).step_by(5).map(|h| h as f32) {
                let c = max_srgb_chroma(l, h);
                let color = Oklch { l, c, h };
                assert!(color.in_gamut(), "{color:?}");
                let linear = color.lab().to_linear();
                assert!(linear.iter().all(|&c| (-1e-3..=1.0 + 1e-3).contains(&c)));
                assert!(color.srgb().iter().all(|c| (0.0..=1.0).contains(c)));
                // And no more could be shown
                if (0.05..0.95).contains(&l) {
                    assert!(!(Oklch { l, c: c + 0.001, h }).in_gamut(), "{color:?}");
                }
            }
        }
        // sRGB's red, at the edge of its gamut
        let red = Oklch::from_srgb(hex(0xff0000));
        assert!((relative_chroma(red) - 1.0).abs() < 0.01);
        assert!(relative_chroma(Oklch::from_srgb(hex(0x808080))) < 1e-4);
    }

    #[test]
    fn contrast_is_measured_as_wcag_has_it() {
        assert!((contrast_ratio(hex(0x000000), hex(0xffffff)) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(hex(0x777777), hex(0xffffff)) - 4.48).abs() < 0.01);
        assert_eq!(blend(hex(0x000000), 0.5, hex(0xffffff)), [0.5; 3]);
    }

    // The contrast that the plan for the surfaces gives, at the hue with
    // the least
    #[test]
    fn text_keeps_its_contrast_on_every_cover() {
        let dimmed = 0.55;
        for dark in [false, true] {
            let (fg, alpha) = adwaita_text(dark);
            let text =
                |bg: [f32; 3], opacity: f32| contrast_ratio(blend(fg, alpha * opacity, bg), bg);
            let min_dimmed = if dark { 4.5 } else { 3.0 };
            for h in (0..360).step_by(5).map(|h| h as f32) {
                for c in [0.05, 0.12, 0.25] {
                    for l in [0.3, 0.6, 0.85] {
                        let color = Oklch { l, c, h };
                        let theme = CoverTheme {
                            primary: Some(color),
                            secondary: Some(color),
                            accent: Some(color),
                        };
                        let resolved = ResolvedTheme::for_scheme(&theme, dark);
                        let surfaces = resolved.surfaces.unwrap();
                        let accent = resolved.accent.unwrap();
                        for bg in [&surfaces.base, &surfaces.stage[0], &surfaces.stage[1]] {
                            let bg = shown(bg);
                            assert!(text(bg, 1.0) >= 7.0, "{color:?} dark {dark}");
                            assert!(text(bg, dimmed) >= min_dimmed, "{color:?} dark {dark}");
                            let standalone = contrast_ratio(shown(&accent.standalone), bg);
                            assert!(standalone >= 4.5, "{color:?} dark {dark}: {standalone}");
                        }
                        let on_accent = contrast_ratio(shown(&accent.fg), shown(&accent.bg));
                        assert!(on_accent >= 4.5, "{color:?}: {on_accent}");
                        if dark {
                            let l = Oklch::from_rgba(&accent.standalone).l;
                            assert!(l >= DARK_ACCENT_MIN_LIGHTNESS - 0.005, "{color:?}: {l}");
                        }
                        for color in [surfaces.base, surfaces.stage[0], accent.bg] {
                            assert!(rgb(&color).iter().all(|c| (0.0..=1.0).contains(c)));
                        }
                    }
                }
            }
        }
    }

    // The figures in the comments of the surfaces
    #[test]
    fn surfaces_have_the_contrast_their_comments_say() {
        let worst = |target: Target, dark: bool, opacity: f32| {
            let (fg, alpha) = adwaita_text(dark);
            (0..360)
                .map(|h| {
                    let source = Oklch {
                        l: 0.6,
                        c: 0.3,
                        h: h as f32,
                    };
                    let bg = surface(source, target).srgb();
                    contrast_ratio(blend(fg, alpha * opacity, bg), bg)
                })
                .fold(f32::INFINITY, f32::min)
        };
        let close = |a: f32, b: f32| (a - b).abs() < 0.05;
        assert!(close(worst(LIGHT.base, false, 1.0), 11.46));
        assert!(close(worst(LIGHT.base, false, 0.55), 3.17));
        assert!(close(worst(LIGHT.glow, false, 1.0), 9.84));
        assert!(close(worst(LIGHT.glow, false, 0.55), 3.05));
        assert!(close(worst(DARK.base, true, 1.0), 17.39));
        assert!(close(worst(DARK.base, true, 0.55), 6.00));
        assert!(close(worst(DARK.glow, true, 1.0), 12.27));
        assert!(close(worst(DARK.glow, true, 0.55), 4.82));
    }

    // White has at least 4.72:1 on the accent's background, yellow included
    #[test]
    fn white_reads_on_every_accent() {
        for h in (0..360).map(|h| h as f32) {
            let theme = CoverTheme {
                accent: Some(Oklch { l: 0.8, c: 0.2, h }),
                ..CoverTheme::default()
            };
            let accent = ResolvedTheme::for_scheme(&theme, false).accent.unwrap();
            let ratio = contrast_ratio([1.0; 3], shown(&accent.bg));
            assert!(ratio >= 4.7, "{h}: {ratio}");
        }
    }

    // Vivid colors are tinted the most, muted ones barely, at the lightness
    // of the surface whatever their own. A deep navy, a third as chromatic
    // as a vivid red, as sRGB can show little chroma that dark, still gets
    // about half the tint, more than twice a sepia's, which is about as
    // chromatic
    #[test]
    fn surfaces_follow_how_vivid_the_cover_is() {
        let base = |source| surface(source, LIGHT.base);
        let vivid = base(Oklch::from_srgb(hex(0xc83d2c)));
        let navy = base(Oklch::from_srgb(hex(0x1b2a4a)));
        let sepia = base(Oklch::from_srgb(hex(0x8a7a66)));
        assert_eq!(vivid.l, LIGHT.base.l);
        assert!((vivid.c - LIGHT.base.cap).abs() < 0.001, "{vivid:?}");
        assert!(navy.c > 0.4 * LIGHT.base.cap, "{navy:?}");
        assert!(navy.c > 2.0 * sepia.c, "{navy:?} {sepia:?}");
        assert!(sepia.c < 0.3 * LIGHT.base.cap, "{sepia:?}");
    }

    // A main color too muted to tint the window, as the slate blue of the
    // cover of Mysliveček's oratorio, leaves it the system's colors, though
    // a red detail still makes the accent color; a muted brown just vivid
    // enough tints it
    #[test]
    fn muted_covers_keep_the_window_s_colors() {
        let slate = 0x5e6787;
        assert!(vibrancy(Oklch::from_srgb(hex(slate))) < 0.05);
        let palette = [(slate, 0.7), (0x1a1a1a, 0.27), (0xc02020, 0.03)];
        let theme = roles(&palette);
        assert_eq!(theme.primary, None);
        assert_eq!(theme.secondary, None);
        assert_eq!(nearest(&palette, theme.accent), Some(0xc02020));
        assert_eq!(theme.stage_colors(), None);

        let brown = 0x795c50;
        assert!(vibrancy(Oklch::from_srgb(hex(brown))) > MIN_VIBRANCY);
        let theme = roles(&[(brown, 0.7), (0x1a1a1a, 0.3)]);
        assert_eq!(nearest(&[(brown, 0.7)], theme.primary), Some(brown));
    }

    #[test]
    fn gray_covers_have_no_colors() {
        assert_eq!(
            roles(&[(0x202020, 0.6), (0xd8d8d8, 0.3), (0x777779, 0.1)]),
            CoverTheme::default()
        );
        assert_eq!(roles(&[]), CoverTheme::default());
        assert_eq!(CoverTheme::from_samples(&[]), CoverTheme::default());
        let grays: Vec<[u8; 3]> = (0..500).map(|i| [(i % 250) as u8; 3]).collect();
        assert_eq!(CoverTheme::from_samples(&grays), CoverTheme::default());
        assert_eq!(stylesheet(&CoverTheme::default()), "");
        assert_eq!(CoverTheme::default().stage_colors(), None);
    }

    // A black and white photo with a small red detail keeps the window's
    // colors, but takes its accent color from the detail
    #[test]
    fn small_details_make_only_the_accent_color() {
        let palette = [(0x303030, 0.55), (0xc0c0c0, 0.42), (0xc02020, 0.03)];
        let theme = roles(&palette);
        assert_eq!(theme.primary, None);
        assert_eq!(theme.secondary, None);
        assert_eq!(nearest(&palette, theme.accent), Some(0xc02020));

        let css = stylesheet(&theme);
        assert!(css.contains("--cover-light-accent-bg"));
        assert!(!css.contains("-base"));
        assert_eq!(theme.stage_colors(), None);
    }

    // On a white cover with black type, a red logo is a third of the pixels
    // that aren't white, but only 2% of the cover: it makes the accent
    // color, and the window keeps its own colors
    #[test]
    fn the_white_of_the_paper_counts_as_part_of_the_cover() {
        let samples: Vec<[u8; 3]> = (0..48 * 48)
            .map(|i| match i % 50 {
                0 => [200, 30, 30],
                1..=3 => [20, 20, 20],
                _ => [255, 255, 255],
            })
            .collect();
        let (clusters, coverage) = clusters_of(&samples);
        assert!((coverage - 0.08).abs() < 0.005, "{coverage}");
        let red = clusters.iter().find(|c| c.is_chromatic()).unwrap();
        assert!(red.share > PRIMARY_MIN_SHARE, "{clusters:?}");

        let theme = CoverTheme::from_samples(&samples);
        assert_eq!(theme.primary, None);
        assert_eq!(theme.secondary, None);
        let accent = theme.accent.unwrap();
        assert!(hue_distance(accent.h, Oklch::from_srgb(hex(0xc81e1e)).h) < 5.0);

        // Only white is the same as nothing
        assert_eq!(clusters_of(&[[255; 3]; 10]), (vec![], 0.0));
        assert_eq!(clusters_of(&[]), (vec![], 0.0));
    }

    // The palettes below are those of real covers, with their shares, as
    // color-thief made them; they test the roles, not what k-means makes of
    // those covers

    #[test]
    fn vivid_colors_win_over_muted_ones() {
        // Bortnyansky's Sacred Concertos, Vol. 1 (Polyansky): the main
        // color is red, and the second the blue
        let palette = [
            (0xc83d2c, 0.589),
            (0x0f578f, 0.249),
            (0xdac8a2, 0.122),
            (0x958da4, 0.040),
        ];
        assert_eq!(accent(&palette), Some(0xc83d2c));
        assert_eq!(primary(&palette), Some(0xc83d2c));
        assert_eq!(nearest(&palette, roles(&palette).secondary), Some(0x0f578f));

        // Borodin's Requiem (Geoffrey Simon): red lettering on pale green
        let palette = [
            (0xd2e0b0, 0.935),
            (0xa51736, 0.027),
            (0x6d8680, 0.035),
            (0x647464, 0.003),
        ];
        assert_eq!(accent(&palette), Some(0xa51736));
        assert_eq!(primary(&palette), Some(0xd2e0b0));
    }

    // Colors that cover little of the cover only win when they're much more
    // chromatic than the main ones
    #[test]
    fn small_details_dont_make_the_accent_color() {
        // Brahms's Requiem (Bernius): a purple painting with red streaks
        let palette = [
            (0x6e3163, 0.913),
            (0xd5cfd0, 0.045),
            (0xcf5c64, 0.006),
            (0xac84ac, 0.036),
        ];
        assert_eq!(accent(&palette), Some(0x6e3163));
        assert_eq!(primary(&palette), Some(0x6e3163));

        // The Krasiński Codex: teal, with a narrow strip of deep red on the
        // side, more chromatic than the teal
        let palette = [
            (0x2fa686, 0.802),
            (0xae302f, 0.101),
            (0xd3ab60, 0.058),
            (0x94d491, 0.039),
        ];
        assert_eq!(accent(&palette), Some(0x2fa686));
        assert_eq!(primary(&palette), Some(0x2fa686));

        // Bach's Goldberg Variations (Pietro De Maria): a gray photo with a
        // gold title, and a speck of red
        let palette = [
            (0xadadad, 0.737),
            (0x1e2429, 0.095),
            (0x923e41, 0.005),
            (0x897443, 0.163),
        ];
        assert_eq!(accent(&palette), Some(0x897443));
    }

    // The teal of the Krasiński Codex, split in two by lightness, as k-means
    // does, loses the accent to the red strip unless they're merged: 0.0909
    // for each half, 0.0918 for the red
    #[test]
    fn regions_split_by_lightness_are_merged() {
        let teal = Oklch::from_srgb(hex(0x2fa686));
        let half = |l| Oklch { l, ..teal }.lab();
        let split = [
            (half(0.6), 0.40),
            (half(0.7), 0.40),
            (Oklab::from_srgb(hex(0xae302f)), 0.101),
            (Oklab::from_srgb(hex(0xd3ab60)), 0.058),
        ]
        .map(|(color, share)| Cluster { color, share });
        assert!(split[0].color.distance(split[1].color) > MERGE_DISTANCE);
        let unmerged = CoverTheme::from_clusters(&split, 1.0).accent.unwrap();
        assert!(hue_distance(unmerged.h, Oklch::from_srgb(hex(0xae302f)).h) < 5.0);

        let merged = merge(split.to_vec());
        assert_eq!(merged.len(), 3);
        let accent = CoverTheme::from_clusters(&merged, 1.0).accent.unwrap();
        assert!(hue_distance(accent.h, teal.h) < 1.0);
        let total = |clusters: &[Cluster]| clusters.iter().map(|c| c.share).sum::<f32>();
        assert!((total(&merged) - total(&split)).abs() < 1e-6);
        assert!((merged[0].share - 0.8).abs() < 1e-6);
    }

    // A monochromatic cover gets a second color next to its main one
    #[test]
    fn covers_of_one_hue_get_a_neighbor() {
        let theme = roles(&[(0x0f578f, 0.7), (0x101418, 0.3)]);
        let (primary, secondary) = (theme.primary.unwrap(), theme.secondary.unwrap());
        assert!((hue_distance(primary.h, secondary.h) - ANALOGOUS_HUE_SHIFT).abs() < 0.01);
        assert!(secondary.c < primary.c);
    }

    // A teal background with a little noise, and a noisy strip of many
    // oranges and browns, which color-thief put first in its palette
    #[test]
    fn the_largest_region_makes_the_accent_color() {
        let samples: Vec<[u8; 3]> = (0..48 * 48)
            .map(|i| {
                let (x, y) = (i % 48, i / 48);
                if y < 41 {
                    let noise = ((x * 7 + y * 13) % 3) as u8;
                    [40 + noise, 150 + noise, 125 + noise]
                } else {
                    [
                        150 + (x * 2 % 80) as u8,
                        80 + ((x * 3 + y * 5) % 70) as u8,
                        50 + ((x * 5) % 60) as u8,
                    ]
                }
            })
            .collect();
        let (clusters, coverage) = clusters_of(&samples);
        assert_eq!(coverage, 1.0);
        assert!((clusters.iter().map(|c| c.share).sum::<f32>() - 1.0).abs() < 0.001);
        let teal = Oklch::from_srgb(hex(0x2a9880));
        let teal_share: f32 = clusters
            .iter()
            .filter(|c| hue_distance(c.lch().h, teal.h) < 10.0)
            .map(|c| c.share)
            .sum();
        assert!(teal_share > 0.8, "{clusters:?}");

        let theme = CoverTheme::from_clusters(&clusters, coverage);
        assert!(hue_distance(theme.accent.unwrap().h, teal.h) < 10.0);
        assert!(hue_distance(theme.primary.unwrap().h, teal.h) < 10.0);
    }

    // The same teal as a gradient from dark to light, which k-means splits
    // by lightness, beside a strip of red a tenth of the cover
    #[test]
    fn a_gradient_stays_one_region() {
        let samples: Vec<[u8; 3]> = (0..48 * 48)
            .map(|i| {
                let (x, y) = (i % 48, i / 48);
                if x < 43 {
                    let t = y as f32 / 47.0;
                    let mix = |dark: f32, light: f32| (dark + (light - dark) * t) as u8;
                    [mix(20.0, 80.0), mix(110.0, 200.0), mix(90.0, 170.0)]
                } else {
                    [174, 48, 47]
                }
            })
            .collect();
        let clusters = kmeans(
            &samples
                .iter()
                .map(|p| Oklab::from_srgb(p.map(|c| f32::from(c) / 255.0)))
                .collect::<Vec<_>>(),
        );
        let teal_h = Oklch::from_srgb([50.0 / 255.0, 155.0 / 255.0, 130.0 / 255.0]).h;
        let teal_clusters = clusters
            .iter()
            .filter(|c| hue_distance(c.lch().h, teal_h) < 15.0)
            .count();
        assert!(teal_clusters >= 2, "{clusters:?}");

        let theme = CoverTheme::from_samples(&samples);
        assert!(
            hue_distance(theme.accent.unwrap().h, teal_h) < 15.0,
            "{theme:?}"
        );
    }

    #[test]
    fn the_same_cover_has_the_same_colors() {
        let samples: Vec<[u8; 3]> = (0..2304_u32)
            .map(|i| {
                [
                    (i * 7 % 256) as u8,
                    (i * 13 % 256) as u8,
                    (i * 29 % 256) as u8,
                ]
            })
            .collect();
        assert_eq!(
            CoverTheme::from_samples(&samples),
            CoverTheme::from_samples(&samples)
        );
    }

    // Both schemes are in one stylesheet, which the app's stylesheet picks
    // from, for each of the colors
    #[test]
    fn the_stylesheet_has_both_schemes() {
        let theme = roles(&[(0xc83d2c, 0.6), (0x0f578f, 0.4)]);
        let css = stylesheet(&theme);
        assert!(css.starts_with(":root {--cover-light-base: rgb("));
        let app = include_str!("gtk/style.css");
        let (light, dark) = app
            .split_once("/* The colors of \"Match Cover Art\" in the dark scheme */")
            .unwrap();
        for name in COLOR_NAMES {
            for scheme in ["light", "dark"] {
                assert!(
                    css.contains(&format!("--cover-{scheme}-{name}: ")),
                    "{name}"
                );
            }
            assert!(light.contains(&format!("--cover-{name}: var(--cover-light-{name});")));
            assert!(dark.contains(&format!("--cover-{name}: var(--cover-dark-{name});")));
        }
        assert_eq!(theme.stage_colors().unwrap().light.len(), 2);
        assert_ne!(
            theme.stage_colors().unwrap().light,
            theme.stage_colors().unwrap().dark
        );
    }
}
