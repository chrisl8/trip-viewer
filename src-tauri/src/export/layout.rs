//! Geometry and ffmpeg argument construction for composite clip export.
//!
//! Everything in here is pure (no I/O, no Tauri) so the layout maths and
//! the filter graph can be unit-tested without spawning ffmpeg.
//!
//! The export takes one *main* channel at 1920x1080 and places the other
//! channels (and optionally a GPS mini-map) next to it or on top of it:
//!
//! - [`LayoutKind::Side`]: the main video keeps the left 1920x1080 and the
//!   small videos are stacked in a column on the right. Nothing is covered
//!   (burned-in date/speed/coordinates stay readable).
//! - [`LayoutKind::Pip`]: picture-in-picture. The canvas stays 1920x1080
//!   and the small videos sit along the top or bottom edge.
//! - [`LayoutKind::Surround`]: the four cameras of a surround view together,
//!   without a main one and without a map, as in the player
//!   (`surroundLayout.ts`).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::model::{LABEL_FRONT, LABEL_LEFT_MIRROR, LABEL_REAR, LABEL_RIGHT_MIRROR};

pub const MAIN_W: u32 = 1920;
pub const MAIN_H: u32 = 1080;
/// Every input is resampled to this frame rate before compositing, since
/// channels of one camera can differ (70mai T800: front 25 fps, rear and
/// cabin 30 fps).
pub const OUT_FPS: u32 = 30;
const PIP_MARGIN: u32 = 20;
/// Mini-map is rendered once per second and held; GPS only updates at 1 Hz.
pub const MAP_FPS: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LayoutKind {
    Side,
    Pip,
    Surround,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SlotSize {
    Small,
    Medium,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PipEdge {
    Top,
    Bottom,
}

/// Output quality, as an x264 CRF. Dashcam footage is detailed and noisy,
/// so the best setting makes very large files; `Balanced` is the default
/// and `Small` is meant for messaging apps and email.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportQuality {
    High,
    Balanced,
    Small,
}

/// Video codec of the exported file. H.264 plays everywhere; H.265 makes
/// files roughly 40% smaller at the same look, but is slower to encode and
/// not every player or messaging app handles it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ExportCodec {
    #[default]
    H264,
    H265,
}

impl ExportQuality {
    /// CRF for the chosen codec. x265's scale is about 3 steps higher than
    /// x264's for the same visual quality.
    pub fn crf(self, codec: ExportCodec) -> u32 {
        let base = match self {
            ExportQuality::High => 20,
            ExportQuality::Balanced => 25,
            ExportQuality::Small => 30,
        };
        match codec {
            ExportCodec::H264 => base,
            ExportCodec::H265 => base + 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub canvas_w: u32,
    pub canvas_h: u32,
    pub main: Rect,
    /// One rect per small slot, in the order the slots were requested.
    pub slots: Vec<Rect>,
}

const SURROUND_GAP: u32 = 4;
/// Front and rear at the size a GM Surround Vision Recorder stores them.
const SURROUND_MIDDLE: (u32, u32) = (960, 540);
/// The mirrors are as high as front and rear together, and keep their shape.
const SURROUND_MIRROR: (u32, u32) = (610, 2 * 540 + SURROUND_GAP);
const SURROUND_CANVAS: (u32, u32) = (
    2 * (SURROUND_MIRROR.0 + SURROUND_GAP) + SURROUND_MIDDLE.0,
    SURROUND_MIRROR.1,
);

/// Where a camera goes in the surround view, and the ffmpeg filter that turns
/// it so that forward is up. `None` if it isn't one of the four.
pub fn surround_cell(label: &str) -> Option<(Rect, &'static str)> {
    let middle_x = SURROUND_MIRROR.0 + SURROUND_GAP;
    let (x, y, (w, h), turn) = match label {
        LABEL_LEFT_MIRROR => (0, 0, SURROUND_MIRROR, "transpose=cclock,"),
        LABEL_FRONT => (middle_x, 0, SURROUND_MIDDLE, ""),
        LABEL_REAR => (middle_x, SURROUND_MIDDLE.1 + SURROUND_GAP, SURROUND_MIDDLE, ""),
        LABEL_RIGHT_MIRROR => (
            middle_x + SURROUND_MIDDLE.0 + SURROUND_GAP,
            0,
            SURROUND_MIRROR,
            "transpose=clock,",
        ),
        _ => return None,
    };
    Some((Rect { x, y, w, h }, turn))
}

fn even_down(v: u32) -> u32 {
    v & !1
}

/// Compute the canvas and slot rectangles for `n_slots` small tiles. Not for
/// the surround view, where a camera's place depends on which one it is.
pub fn plan_layout(kind: LayoutKind, size: SlotSize, edge: PipEdge, n_slots: usize) -> Plan {
    let main = Rect {
        x: 0,
        y: 0,
        w: MAIN_W,
        h: MAIN_H,
    };
    if n_slots == 0 {
        return Plan {
            canvas_w: MAIN_W,
            canvas_h: MAIN_H,
            main,
            slots: vec![],
        };
    }
    let n = n_slots as u32;
    match kind {
        LayoutKind::Surround => unreachable!("see surround_cell"),
        LayoutKind::Side => {
            let requested = match size {
                SlotSize::Small => 270,
                SlotSize::Medium => 360,
                SlotSize::Large => 540,
            };
            // The column can never be taller than the main video.
            let h = even_down(requested.min(MAIN_H / n));
            let w = even_down(h * 16 / 9);
            let slots = (0..n)
                .map(|i| Rect {
                    x: MAIN_W,
                    y: i * h,
                    w,
                    h,
                })
                .collect();
            Plan {
                canvas_w: MAIN_W + w,
                canvas_h: MAIN_H,
                main,
                slots,
            }
        }
        LayoutKind::Pip => {
            let requested = match size {
                SlotSize::Small => 384,
                SlotSize::Medium => 512,
                SlotSize::Large => 640,
            };
            let max_w = (MAIN_W - (n + 1) * PIP_MARGIN) / n;
            let w = even_down(requested.min(max_w));
            let h = even_down(w * 9 / 16);
            let y = match edge {
                PipEdge::Top => PIP_MARGIN,
                PipEdge::Bottom => MAIN_H - PIP_MARGIN - h,
            };
            let slots = (0..n)
                .map(|i| Rect {
                    x: PIP_MARGIN + i * (w + PIP_MARGIN),
                    y,
                    w,
                    h,
                })
                .collect();
            Plan {
                canvas_w: MAIN_W,
                canvas_h: MAIN_H,
                main,
                slots,
            }
        }
    }
}

/// Everything `build_args` needs. Channel inputs are numbered by their
/// position in `channel_lists`; the optional map video comes right after
/// them.
pub struct ExportSpec<'a> {
    pub layout: LayoutKind,
    pub slot_size: SlotSize,
    pub pip_edge: PipEdge,
    pub quality: ExportQuality,
    pub codec: ExportCodec,
    /// Where in the concatenated input the clip starts, and how long it is.
    pub trim_start_s: f64,
    pub duration_s: f64,
    /// ffmpeg concat-demuxer list file for each channel.
    pub channel_lists: &'a [PathBuf],
    /// Camera of each entry of `channel_lists`.
    pub labels: &'a [String],
    /// Index into `channel_lists` of the full-size channel.
    pub main: usize,
    /// Indices into `channel_lists` of the small tiles, in display order.
    pub slots: &'a [usize],
    /// The mini-map as a small lossless video (1 fps, see `MAP_FPS`). The
    /// map takes the last small slot.
    pub map: Option<&'a Path>,
    /// (channel index, volume multiplier). Empty = no audio track.
    pub audio: &'a [(usize, f64)],
    /// Time shift in seconds per channel (same order as `channel_lists`;
    /// missing entries mean none). Positive = show that channel later.
    pub delays_s: &'a [f64],
    /// Parts of the clip without a recording, per channel (see `Fit`; missing
    /// entries mean none). The channel isn't shown there.
    pub gaps: &'a [Vec<(f64, f64)>],
    /// Channels to read from the start of their list instead of seeking to the
    /// clip (missing entries mean seek). Needed if the clip starts before the
    /// second keyframe: ffmpeg before 9.1 can then leave out the whole first
    /// recording. It costs nothing, as decoding starts at the first one anyway.
    pub from_start: &'a [bool],
    pub output: &'a Path,
}

impl ExportSpec<'_> {
    fn delay_of(&self, channel: usize) -> f64 {
        self.delays_s.get(channel).copied().unwrap_or(0.0)
    }

    fn gaps_of(&self, channel: usize) -> &[(f64, f64)] {
        self.gaps.get(channel).map_or(&[], Vec::as_slice)
    }

    /// What to add to a channel's time after it was reset to start at 0: if the
    /// clip starts where the channel has no recording, what ffmpeg reads first
    /// belongs to the end of that gap.
    fn late_start(&self, channel: usize) -> String {
        match self.gaps_of(channel).first() {
            Some(&(start, end)) if start <= 0.0 => format!("+{end:.3}/TB"),
            _ => String::new(),
        }
    }

    /// Option for `overlay` that hides the channel in its gaps.
    fn hidden_in_gaps(&self, channel: usize) -> String {
        let gaps: Vec<String> = self
            .gaps_of(channel)
            .iter()
            .map(|(start, end)| format!("gte(t,{start:.3})*lt(t,{end:.3})"))
            .collect();
        if gaps.is_empty() {
            return String::new();
        }
        format!(":enable='not({})'", gaps.join("+"))
    }

    /// The filter that cuts off what comes before the clip, for a channel that
    /// is read from the start. `name` is `trim` or `atrim`.
    fn cut(&self, channel: usize, name: &str) -> String {
        let (from, _) = self.seek_and_lead(channel);
        if self.reads_from_start(channel) && from > 0.0 {
            format!("{name}=start={from:.3},")
        } else {
            String::new()
        }
    }

    fn reads_from_start(&self, channel: usize) -> bool {
        self.from_start.get(channel).copied().unwrap_or(false)
    }

    /// Where to start reading a channel, and how long to hold its first
    /// frame / stay silent first. A delayed channel is read earlier; if
    /// that would be before the start of the recording, the missing part
    /// becomes the lead-in.
    pub fn seek_and_lead(&self, channel: usize) -> (f64, f64) {
        let want = self.trim_start_s - self.delay_of(channel);
        if want >= 0.0 {
            (want, 0.0)
        } else {
            (0.0, -want)
        }
    }
}

/// Number of small slots including the map, which is what drives layout.
pub fn slot_count(slots: usize, has_map: bool) -> usize {
    slots + usize::from(has_map)
}

/// Dimensions of the map tile for this layout, so the mini-map can be
/// rendered at exactly the size it will be shown at.
pub fn map_tile_size(
    kind: LayoutKind,
    size: SlotSize,
    edge: PipEdge,
    channel_slots: usize,
) -> (u32, u32) {
    let plan = plan_layout(kind, size, edge, slot_count(channel_slots, true));
    let r = plan.slots[plan.slots.len() - 1];
    (r.w, r.h)
}

fn fit(w: u32, h: u32) -> String {
    format!(
        "scale={w}:{h}:force_original_aspect_ratio=decrease,\
         pad={w}:{h}:(ow-iw)/2:(oh-ih)/2,setsar=1"
    )
}

/// Build the `-filter_complex` graph. Returns the graph and whether it
/// produces an `[aout]` audio label.
pub fn build_filter_graph(spec: &ExportSpec<'_>) -> (String, bool) {
    let n_slots = slot_count(spec.slots.len(), spec.map.is_some());
    // What to do with a channel before it is scaled.
    let mut turns = vec![""; spec.channel_lists.len()];
    let plan = if spec.layout == LayoutKind::Surround {
        // `prepare` only lets the four cameras through, and no map.
        let mut cell = |ch: usize| {
            let (rect, turn) = surround_cell(&spec.labels[ch]).expect("a surround camera");
            turns[ch] = turn;
            rect
        };
        Plan {
            canvas_w: SURROUND_CANVAS.0,
            canvas_h: SURROUND_CANVAS.1,
            main: cell(spec.main),
            slots: spec.slots.iter().map(|&ch| cell(ch)).collect(),
        }
    } else {
        plan_layout(spec.layout, spec.slot_size, spec.pip_edge, n_slots)
    };
    let dur = spec.duration_s;
    let mut parts: Vec<String> = Vec::new();

    parts.push(format!(
        "color=c=black:s={}x{}:r={OUT_FPS}:d={dur:.3}[bg]",
        plan.canvas_w, plan.canvas_h
    ));

    // The clip start/length are applied as input options (`-ss`/`-t`, see
    // `build_args`) so ffmpeg seeks instead of decoding everything before
    // the clip; the graph only has to reset timestamps.
    let trimmed = |idx: usize, w: u32, h: u32, label: &str| {
        let (_, lead) = spec.seek_and_lead(idx);
        let hold = if lead > 0.0 {
            format!(",tpad=start_duration={lead:.3}:start_mode=clone")
        } else {
            String::new()
        };
        format!(
            "[{idx}:v]{}setpts=PTS-STARTPTS{}{hold},fps={OUT_FPS},{}{}[{label}]",
            spec.cut(idx, "trim"),
            spec.late_start(idx),
            turns[idx],
            fit(w, h)
        )
    };

    parts.push(trimmed(spec.main, plan.main.w, plan.main.h, "main"));
    for (k, &ch) in spec.slots.iter().enumerate() {
        let r = plan.slots[k];
        parts.push(trimmed(ch, r.w, r.h, &format!("s{k}")));
    }
    if spec.map.is_some() {
        let k = spec.slots.len();
        let r = plan.slots[k];
        let map_idx = spec.channel_lists.len();
        parts.push(format!(
            "[{map_idx}:v]fps={OUT_FPS},{}[s{k}]",
            fit(r.w, r.h)
        ));
    }

    // Chain the overlays: bg <- main <- s0 <- s1 ...
    parts.push(format!(
        "[bg][main]overlay={}:{}{}[o0]",
        plan.main.x,
        plan.main.y,
        spec.hidden_in_gaps(spec.main)
    ));
    for (k, r) in plan.slots.iter().enumerate().take(n_slots) {
        // The map, which comes last, has no gaps.
        let hidden = spec.slots.get(k).map_or(String::new(), |&ch| spec.hidden_in_gaps(ch));
        parts.push(format!("[o{k}][s{k}]overlay={}:{}{hidden}[o{}]", r.x, r.y, k + 1));
    }
    parts.push(format!("[o{n_slots}]format=yuv420p[vout]"));

    let has_audio = !spec.audio.is_empty();
    if has_audio {
        for (k, &(ch, vol)) in spec.audio.iter().enumerate() {
            let (_, lead) = spec.seek_and_lead(ch);
            let silence = if lead > 0.0 {
                format!(",adelay={}:all=1", (lead * 1000.0).round() as u64)
            } else {
                String::new()
            };
            // Fill gaps with silence, or later sound would move up.
            let fill = if spec.gaps_of(ch).is_empty() {
                ""
            } else {
                ",aresample=async=1:first_pts=0"
            };
            let late = spec.late_start(ch);
            let cut = spec.cut(ch, "atrim");
            parts.push(format!(
                "[{ch}:a]{cut}asetpts=PTS-STARTPTS{late}{fill}{silence},volume={vol:.3}[a{k}]"
            ));
        }
        if spec.audio.len() == 1 {
            parts.push("[a0]anull[aout]".to_string());
        } else {
            let n = spec.audio.len();
            let ins: String = (0..n).map(|k| format!("[a{k}]")).collect();
            // amix divides each input by N; multiply back so the chosen
            // volumes mean what the user set (works on every ffmpeg
            // version, unlike amix's `normalize=0`).
            parts.push(format!(
                "{ins}amix=inputs={n}:duration=longest:dropout_transition=0,volume={n}[aout]"
            ));
        }
    }

    (parts.join(";"), has_audio)
}

/// Full ffmpeg argument list (without the binary and without the
/// `-y -hide_banner -progress ...` housekeeping flags, which the runner
/// adds).
pub fn build_args(spec: &ExportSpec<'_>) -> Vec<String> {
    let mut a: Vec<String> = Vec::new();
    for (idx, list) in spec.channel_lists.iter().enumerate() {
        // Seek to the clip start inside the concatenated channel (the
        // lists carry per-file durations, which is what makes seeking
        // across files possible) and read only as much as the clip needs.
        let (from, _) = spec.seek_and_lead(idx);
        let mut length = spec.duration_s;
        if spec.reads_from_start(idx) {
            length += from; // the filter graph cuts this off
        } else {
            a.push("-ss".into());
            a.push(format!("{from:.3}"));
        }
        a.push("-t".into());
        a.push(format!("{length:.3}"));
        a.extend(["-f", "concat", "-safe", "0", "-i"].map(String::from));
        a.push(list.to_string_lossy().into_owned());
    }
    if let Some(map) = spec.map {
        a.push("-i".into());
        a.push(map.to_string_lossy().into_owned());
    }

    let (graph, has_audio) = build_filter_graph(spec);
    a.push("-filter_complex".into());
    a.push(graph);
    a.extend(["-map", "[vout]"].map(String::from));
    if has_audio {
        a.extend(["-map", "[aout]"].map(String::from));
    } else {
        a.push("-an".into());
    }
    a.push("-t".into());
    a.push(format!("{:.3}", spec.duration_s));
    match spec.codec {
        ExportCodec::H264 => {
            a.extend(["-c:v", "libx264", "-preset", "veryfast", "-crf"].map(String::from));
        }
        ExportCodec::H265 => {
            a.extend(["-c:v", "libx265", "-preset", "veryfast", "-crf"].map(String::from));
        }
    }
    a.push(spec.quality.crf(spec.codec).to_string());
    a.extend(["-pix_fmt", "yuv420p"].map(String::from));
    if spec.codec == ExportCodec::H265 {
        // "hvc1" is what QuickTime, iOS and macOS Finder need to play it.
        a.extend(["-tag:v", "hvc1", "-x265-params", "log-level=error"].map(String::from));
    }
    if has_audio {
        a.extend(["-c:a", "aac", "-b:a", "128k"].map(String::from));
    }
    a.extend(["-movflags", "+faststart"].map(String::from));
    a.push(spec.output.to_string_lossy().into_owned());
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all_even(p: &Plan) -> bool {
        let even = |r: &Rect| (r.x | r.y | r.w | r.h) & 1 == 0;
        (p.canvas_w | p.canvas_h) & 1 == 0 && even(&p.main) && p.slots.iter().all(even)
    }

    #[test]
    fn no_slots_is_plain_main() {
        let p = plan_layout(LayoutKind::Side, SlotSize::Medium, PipEdge::Bottom, 0);
        assert_eq!((p.canvas_w, p.canvas_h), (1920, 1080));
        assert!(p.slots.is_empty());
    }

    #[test]
    fn side_medium_three_slots_fills_the_column() {
        let p = plan_layout(LayoutKind::Side, SlotSize::Medium, PipEdge::Bottom, 3);
        assert_eq!((p.canvas_w, p.canvas_h), (2560, 1080));
        assert_eq!(
            p.slots,
            vec![
                Rect {
                    x: 1920,
                    y: 0,
                    w: 640,
                    h: 360
                },
                Rect {
                    x: 1920,
                    y: 360,
                    w: 640,
                    h: 360
                },
                Rect {
                    x: 1920,
                    y: 720,
                    w: 640,
                    h: 360
                },
            ]
        );
        assert!(all_even(&p));
    }

    #[test]
    fn side_large_two_slots_uses_half_height_each() {
        let p = plan_layout(LayoutKind::Side, SlotSize::Large, PipEdge::Bottom, 2);
        assert_eq!((p.canvas_w, p.canvas_h), (1920 + 960, 1080));
        assert_eq!(
            p.slots[1],
            Rect {
                x: 1920,
                y: 540,
                w: 960,
                h: 540
            }
        );
    }

    #[test]
    fn side_column_never_taller_than_main() {
        // 4 slots of 360 would be 1440 tall: clamped to 270.
        let p = plan_layout(LayoutKind::Side, SlotSize::Medium, PipEdge::Bottom, 4);
        assert_eq!(p.slots[0].h, 270);
        assert_eq!(p.slots[3].y + p.slots[3].h, 1080);
        assert_eq!(p.canvas_w, 1920 + 480);
        assert!(all_even(&p));
    }

    #[test]
    fn side_small_leaves_room_below() {
        let p = plan_layout(LayoutKind::Side, SlotSize::Small, PipEdge::Bottom, 2);
        assert_eq!(
            p.slots[0],
            Rect {
                x: 1920,
                y: 0,
                w: 480,
                h: 270
            }
        );
        assert_eq!(p.slots[1].y, 270);
    }

    #[test]
    fn pip_bottom_sits_on_the_bottom_margin() {
        let p = plan_layout(LayoutKind::Pip, SlotSize::Small, PipEdge::Bottom, 2);
        assert_eq!((p.canvas_w, p.canvas_h), (1920, 1080));
        let r = p.slots[0];
        assert_eq!((r.w, r.h), (384, 216));
        assert_eq!(r.y + r.h + 20, 1080);
        assert_eq!(r.x, 20);
        assert_eq!(p.slots[1].x, 20 + 384 + 20);
        assert!(all_even(&p));
    }

    #[test]
    fn pip_top_sits_on_the_top_margin() {
        let p = plan_layout(LayoutKind::Pip, SlotSize::Small, PipEdge::Top, 1);
        assert_eq!(p.slots[0].y, 20);
    }

    #[test]
    fn pip_large_with_many_slots_shrinks_to_fit() {
        let p = plan_layout(LayoutKind::Pip, SlotSize::Large, PipEdge::Bottom, 3);
        let last = p.slots[2];
        assert!(last.x + last.w + 20 <= 1920);
        assert!(all_even(&p));
    }

    fn spec<'a>(
        lists: &'a [PathBuf],
        slots: &'a [usize],
        map: Option<&'a Path>,
        audio: &'a [(usize, f64)],
        out: &'a Path,
    ) -> ExportSpec<'a> {
        ExportSpec {
            layout: LayoutKind::Side,
            slot_size: SlotSize::Medium,
            pip_edge: PipEdge::Bottom,
            quality: ExportQuality::Balanced,
            codec: ExportCodec::H264,
            trim_start_s: 12.5,
            duration_s: 30.0,
            channel_lists: lists,
            labels: &[],
            main: 0,
            slots,
            map,
            audio,
            delays_s: &[],
            gaps: &[],
            from_start: &[],
            output: out,
        }
    }

    fn lists3() -> Vec<PathBuf> {
        vec!["/t/f.txt".into(), "/t/c.txt".into(), "/t/r.txt".into()]
    }

    #[test]
    fn graph_for_three_channels_and_map() {
        let lists = lists3();
        let raw = PathBuf::from("/t/map.mkv");
        let out = PathBuf::from("/t/out.mp4");
        let s = spec(&lists, &[1, 2], Some(&raw), &[(0, 1.0)], &out);
        let (g, audio) = build_filter_graph(&s);
        assert!(audio);
        assert!(g.starts_with("color=c=black:s=2560x1080:r=30:d=30.000[bg]"));
        // main + two channel tiles + map tile, in order
        assert!(g.contains("[0:v]setpts=PTS-STARTPTS,fps=30"));
        assert!(g.contains("[1:v]setpts=PTS-STARTPTS,fps=30"));
        assert!(g.contains("[2:v]setpts=PTS-STARTPTS,fps=30"));
        // map is input #3 (right after the three channel lists), no seeking
        assert!(g.contains("[3:v]fps=30,scale=640:360"));
        assert!(g.contains("[o0][s0]overlay=1920:0[o1]"));
        assert!(g.contains("[o1][s1]overlay=1920:360[o2]"));
        assert!(g.contains("[o2][s2]overlay=1920:720[o3]"));
        assert!(g.contains("[o3]format=yuv420p[vout]"));
        assert!(g.contains("[0:a]asetpts=PTS-STARTPTS,volume=1.000[a0]"));
        assert!(!g.contains("trim"));
        assert!(g.ends_with("[a0]anull[aout]"));
    }

    #[test]
    fn the_surround_view_turns_the_mirrors_beside_front_and_rear() {
        let mut lists = lists3();
        lists.push("/t/l.txt".into());
        // In another order than on screen: the name decides the place.
        let labels = [LABEL_REAR, LABEL_RIGHT_MIRROR, LABEL_FRONT, LABEL_LEFT_MIRROR].map(String::from);
        let mut s = spec(&lists, &[1, 2, 3], None, &[], Path::new("/o.mp4"));
        s.layout = LayoutKind::Surround;
        s.labels = &labels;
        let (g, _) = build_filter_graph(&s);
        assert!(g.contains("color=c=black:s=2188x1084:"), "{g}");
        assert!(g.contains("[1:v]setpts=PTS-STARTPTS,fps=30,transpose=clock,scale=610:1084:"), "{g}");
        assert!(g.contains("[3:v]setpts=PTS-STARTPTS,fps=30,transpose=cclock,scale=610:1084:"), "{g}");
        assert!(g.contains("[bg][main]overlay=614:544[o0]"), "{g}");
        assert!(g.contains("[o0][s0]overlay=1578:0[o1]"), "{g}");
        assert!(g.contains("[o1][s1]overlay=614:0[o2]"), "{g}");
        assert!(g.contains("[o2][s2]overlay=0:0[o3]"), "{g}");
        assert_eq!(g.matches("transpose").count(), 2);
    }

    #[test]
    fn graph_without_audio_has_no_audio_chain() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let s = spec(&lists, &[1], None, &[], &out);
        let (g, audio) = build_filter_graph(&s);
        assert!(!audio);
        assert!(!g.contains("[aout]"));
        assert!(!g.contains(":a]"));
        let args = build_args(&s);
        assert!(args.contains(&"-an".to_string()));
        assert!(!args.contains(&"-c:a".to_string()));
    }

    #[test]
    fn two_audio_sources_are_mixed_with_makeup_gain() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let s = spec(&lists, &[1], None, &[(0, 1.0), (1, 0.5)], &out);
        let (g, _) = build_filter_graph(&s);
        assert!(g.contains("[1:a]asetpts=PTS-STARTPTS,volume=0.500[a1]"));
        assert!(g.contains("volume=0.500[a1]"));
        assert!(g.contains(
            "[a0][a1]amix=inputs=2:duration=longest:dropout_transition=0,volume=2[aout]"
        ));
    }

    #[test]
    fn args_list_inputs_in_order_and_end_with_output() {
        let lists = lists3();
        let raw = PathBuf::from("/t/map.mkv");
        let out = PathBuf::from("/t/out.mp4");
        let s = spec(&lists, &[1, 2], Some(&raw), &[(0, 1.0)], &out);
        let a = build_args(&s);
        let joined = a.join(" ");
        assert!(joined.starts_with(
            "-ss 12.500 -t 30.000 -f concat -safe 0 -i /t/f.txt \
             -ss 12.500 -t 30.000 -f concat -safe 0 -i /t/c.txt"
        ));
        // the map input is never seeked: its frames already start at clip time 0
        assert!(joined
            .contains("-t 30.000 -f concat -safe 0 -i /t/r.txt -i /t/map.mkv -filter_complex"));
        assert!(joined.contains("-map [vout] -map [aout]"));
        assert!(joined.contains("-t 30.000"));
        assert_eq!(a.last().unwrap(), "/t/out.mp4");
    }

    #[test]
    fn quality_sets_the_crf() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let crf_of = |q: ExportQuality| {
            let mut s = spec(&lists, &[1], None, &[], &out);
            s.quality = q;
            let a = build_args(&s);
            let i = a.iter().position(|x| x == "-crf").unwrap();
            a[i + 1].clone()
        };
        assert_eq!(crf_of(ExportQuality::High), "20");
        assert_eq!(crf_of(ExportQuality::Balanced), "25");
        assert_eq!(crf_of(ExportQuality::Small), "30");
    }

    #[test]
    fn h265_uses_x265_with_the_hvc1_tag() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let mut s = spec(&lists, &[1], None, &[], &out);
        s.codec = ExportCodec::H265;
        let a = build_args(&s);
        let joined = a.join(" ");
        assert!(joined.contains("-c:v libx265"));
        assert!(!joined.contains("libx264"));
        assert!(joined.contains("-tag:v hvc1"));
        let i = a.iter().position(|x| x == "-crf").unwrap();
        assert_eq!(a[i + 1], "28");
        // The default stays H.264 with no tag.
        let d = build_args(&spec(&lists, &[1], None, &[], &out)).join(" ");
        assert!(d.contains("-c:v libx264") && !d.contains("hvc1"));
    }

    #[test]
    fn a_delayed_channel_is_read_earlier() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let delays = [0.0, 1.0, -2.0];
        let mut s = spec(&lists, &[1, 2], None, &[], &out);
        s.delays_s = &delays;
        let joined = build_args(&s).join(" ");
        assert!(joined.contains("-ss 12.500 -t 30.000 -f concat -safe 0 -i /t/f.txt"));
        assert!(joined.contains("-ss 11.500 -t 30.000 -f concat -safe 0 -i /t/c.txt"));
        assert!(joined.contains("-ss 14.500 -t 30.000 -f concat -safe 0 -i /t/r.txt"));
        let (g, _) = build_filter_graph(&s);
        assert!(!g.contains("tpad"));
    }

    #[test]
    fn a_delay_before_the_recording_starts_holds_the_first_frame() {
        let lists = lists3();
        let out = PathBuf::from("/t/out.mp4");
        let delays = [0.0, 1.0, 0.0];
        let mut s = spec(&lists, &[1], None, &[(1, 1.0)], &out);
        s.trim_start_s = 0.25;
        s.delays_s = &delays;
        let joined = build_args(&s).join(" ");
        assert!(joined.contains("-ss 0.000 -t 30.000 -f concat -safe 0 -i /t/c.txt"));
        let (g, _) = build_filter_graph(&s);
        assert!(g.contains(
            "[1:v]setpts=PTS-STARTPTS,tpad=start_duration=0.750:start_mode=clone,fps=30"
        ));
        assert!(g.contains("[1:a]asetpts=PTS-STARTPTS,adelay=750:all=1,volume=1.000[a0]"));
    }

    #[test]
    fn map_tile_size_matches_plan() {
        // T800: two channel tiles + map in the side column, medium.
        assert_eq!(
            map_tile_size(LayoutKind::Side, SlotSize::Medium, PipEdge::Bottom, 2),
            (640, 360)
        );
        assert_eq!(
            map_tile_size(LayoutKind::Pip, SlotSize::Small, PipEdge::Top, 2),
            (384, 216)
        );
    }

    #[test]
    fn a_channel_read_from_the_start_is_cut_in_the_graph() {
        let lists = [PathBuf::from("/t/f.txt"), PathBuf::from("/t/r.txt")];
        let out = Path::new("/t/out.mp4");
        let mut s = spec(&lists, &[1], None, &[(0, 1.0)], out);
        s.from_start = &[true, false];
        let joined = build_args(&s).join(" ");
        assert!(joined.starts_with(
            "-t 42.500 -f concat -safe 0 -i /t/f.txt -ss 12.500 -t 30.000 -f concat -safe 0 -i /t/r.txt"
        ), "{joined}");
        let (g, _) = build_filter_graph(&s);
        assert!(g.contains("[0:v]trim=start=12.500,setpts=PTS-STARTPTS"), "{g}");
        assert!(g.contains("[0:a]atrim=start=12.500,asetpts=PTS-STARTPTS"), "{g}");
        assert!(g.contains("[1:v]setpts=PTS-STARTPTS"), "{g}");
    }
}
