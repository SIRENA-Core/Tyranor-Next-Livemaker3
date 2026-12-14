//! LiveMaker 3 (LSB 117) command reader and interactive scene interpreter.

mod audio;
mod binary;
mod database;
mod expression;
mod snapshot;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
};

use serde::{Deserialize, Deserializer, Serialize};

use crate::archive::key;
use crate::menu::MenuButton;
use crate::project::ProjectValue;
use crate::save::{read_caption, read_caption_from_save_root, LISTED_SLOTS, MAX_SLOT};
use audio::{volume_percent, Audio, AUTOSCRAP, PAUSED, PLAYING, REPEAT, VOLUME};
use binary::{
    Command, InlineImage, Instruction, Properties, Target, TextDecorator, TextLink, Word,
};
use database::Database;
use expression::{append, Expression, NameExpression, Value, Variables};

pub use audio::{AudioEvent, AudioTrack};
pub use binary::Program;
pub use snapshot::{ResumeTarget, VmSnapshot, SNAPSHOT_VERSION};

const STEP_LIMIT: usize = 20_000;
const CALL_LIMIT: usize = 64;
const CHOICE_LIMIT: usize = 64;
const OBJECT_LIMIT: usize = 256;
const TIMED_FRAME_LIMIT: usize = 512;
const HISTORY_LIMIT: usize = 512;
const HISTORY_SCENE_LIMIT: usize = 200;
const READ_POSITION_LIMIT: usize = 65_536;
/// Identical silent waits repeated by a polling loop yield the scene so the host
/// can deliver input instead of spinning to the instruction limit.
const IDLE_POLL_YIELD: u32 = 20;
const WARNING_LIMIT: usize = 64;
const TIMED_DURATION_LIMIT_MS: u64 = 300_000;
/// Flip crossfade frames are ~50 ms long, bounded by the timed frame budget.
const TRANSITION_FRAME_MS: u32 = 50;
const TRANSITION_FRAME_LIMIT: u32 = 16;
/// Object property holding the displayed frame of a multi-frame image.
const PR_INDEX: usize = 0x2d;
const PR_ANGLE: usize = 0x20;
const PR_ONPLAYEND: usize = 0x2c;
const PR_COUNT: usize = 0x2e;
const PR_POWER: usize = 0x5a;
const PR_PARTMOTION: usize = 0x5f;
const PR_MAPSOURCE: usize = 0x6b;
const PR_AMP: usize = 0x6c;
const PR_WAVELEN: usize = 0x6d;
const PR_SCROLLX: usize = 0x6e;
const PR_SCROLLY: usize = 0x6f;
const TIMER_QUANTUM_MS: u64 = 15;
const TIMER_DELAY: usize = 0x1b;
const TIMER_CALLBACK: usize = 0x22;
const ON_LBTN_DOWN: usize = 0x25;
const ON_LBTN_UP: usize = 0x26;
const IGNORE_MOUSE: usize = 0x51;
const ON_MOUSE_IN: usize = 0x68;
const TEXT: usize = 0x33;
const FONT_NAME: usize = 0x10;
const FONT_HEIGHT: usize = 0x11;
const LINE_SPACE: usize = 0x13;
const FONT_COLOR: usize = 0x14;
const MARGIN_X: usize = 0x34;
const MARGIN_Y: usize = 0x35;
const H_ALIGN: usize = 0x36;
const FONT_SHADOW_COLOR: usize = 0x8e;
const FONT_SHADOW: usize = 0x90;
const PADDING_LEFT: usize = 0xac;
const PADDING_RIGHT: usize = 0xad;
const HANDLE_KEY: usize = 0x94;
const READ_ONLY: usize = 0x63;
const IME_MODE: usize = 0xa7;
const TEXT_INPUT_LIMIT: usize = 4096;

#[derive(Debug)]
pub struct ScriptError(String);

impl fmt::Display for ScriptError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(output)
    }
}

impl std::error::Error for ScriptError {}

fn fail(message: impl Into<String>) -> ScriptError {
    ScriptError(message.into())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Scene {
    pub canvas_width: i32,
    pub canvas_height: i32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_layers: Vec<ImageLayer>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_layers: Option<Vec<MessageLayer>>,
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub choice_images: Vec<ChoiceImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choice_menu: Option<ChoiceMenu>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_input: Option<TextInput>,
    /// Interactive visible Slider and Scrollbar controls on the primary screen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sliders: Vec<SliderControl>,
    /// Clickable TpWord hyperlinks active in visible message layers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub text_links: Vec<TextLinkTarget>,
    /// Committed dialogue history entries (backlog), oldest to newest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<HistoryEntry>,
    /// One-shot host backlog modal request triggered by `CallHist (0x1D)` when no
    /// in-game history message box is targeted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backlog_request: Option<BacklogRequest>,
    /// True when the current dialogue page was already visited earlier.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_read: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub timed_frames: Vec<TimedFrame>,
    /// Active visible `Movie (0x0C)` overlays on the primary screen.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub movies: Vec<MovieLayer>,
    /// Looping tracks to restore when loading this point in input history.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AudioTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_events: Vec<AudioEvent>,
    #[serde(default)]
    pub audio_sequence: u64,
    /// Host-side screenshot requests (`SaveScreen`) recorded while producing this
    /// scene. The host captures the previously displayed stage, then clears them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captures: Vec<ScreenCapture>,
    /// Host-side virtual file copies (`CopyFile`) recorded while producing this scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_copies: Vec<FileCopy>,
    /// Native save requests (`GameSave`) recorded while producing this scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub save_requests: Vec<SaveRequest>,
    /// Native load requests (`GameLoad`) recorded while producing this scene.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub load_requests: Vec<LoadRequest>,
    /// Non-fatal degradation diagnostics, deduplicated and stable for replay.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    #[serde(default)]
    pub finished: bool,
}

/// A `SaveScreen` request: the host captures the stage that was displayed before
/// this scene into a virtual image. `width`/`height` are 0 for the original size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenCapture {
    pub name: String,
    pub width: i32,
    pub height: i32,
    /// `TRUE` saves the back buffer instead of the primary screen.
    pub back: bool,
    /// Snapshot of visible back-buffer layers when `back` is true and the back
    /// buffer contains content at capture time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub back_frame: Option<CaptureFrame>,
}

/// Composed offscreen frame captured from the back buffer for `SaveScreen(..., TRUE)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_layers: Vec<ImageLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_layers: Option<Vec<MessageLayer>>,
}

/// A `CopyFile` request between virtual files, e.g. `mem:` -> `save:`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileCopy {
    pub from: String,
    pub to: String,
}

/// A `GameSave` request: the host stores the current position in the original
/// save slot `slot`, captioned with `caption`, optionally resuming at `page:label`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRequest {
    pub slot: i32,
    pub caption: String,
    /// Compiled resume chart from `GameSave (0x26)` when non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// Compiled resume label/line from `GameSave (0x26)` when a resume point is specified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<u32>,
}

/// A `GameLoad` request: the host replaces the current position with slot `slot`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadRequest {
    pub slot: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovieLayer {
    pub name: String,
    pub source: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub volume: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub looping: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub paused: bool,
    #[serde(default = "default_opacity", skip_serializing_if = "opaque")]
    pub opacity: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SliderControl {
    pub name: String,
    pub left: i32,
    pub top: i32,
    pub width: i32,
    pub height: i32,
    pub vertical: bool,
    pub min: i32,
    pub max: i32,
    pub value: i32,
    pub bar_size: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextInput {
    pub prompt: String,
    pub fields: Vec<TextField>,
    pub submit_label: String,
    #[serde(default)]
    pub cancel_label: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TextField {
    pub text: String,
    pub ime_mode: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLayer {
    pub left: i32,
    pub top: i32,
    #[serde(default = "default_opacity", skip_serializing_if = "opaque")]
    pub opacity: u8,
    /// Clip rectangle `[left, top, width, height]` in scene coordinates.
    /// Also used by tiled surfaces and (later) Flip transition frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<[i32; 4]>,
    #[serde(flatten)]
    pub content: LayerContent,
}

/// Flip crossfades are only generated for a non-zero effect and duration; wipe 0
/// keeps the previous instant behavior.
fn crossfade_requested(effect: i32, duration_ms: u32) -> bool {
    effect > 0 && duration_ms > 0
}

/// Clip rectangle object for a crossfade frame: the old/new background is drawn
/// full-canvas, faded layers keep their own clip.
fn background_layer(source: &str, opacity: u8) -> ImageLayer {
    ImageLayer {
        left: 0,
        top: 0,
        opacity,
        clip: None,
        content: LayerContent::Image {
            source: source.to_owned(),
            frame: None,
            frames: None,
        },
    }
}

fn faded(opacity: u8, weight: u32) -> u8 {
    ((u32::from(opacity) * weight + 127) / 255).min(255) as u8
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitionEffect {
    /// LiveMaker wipe effect code (`1` = crossfade, `2+` = geometric wipe / blinds / mask).
    pub wipe: i32,
    /// Normalized transition progress in `0..=1000`.
    pub progress_milli: u16,
    #[serde(default, skip_serializing_if = "is_false")]
    pub reverse: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mask_source: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_params")]
    pub params: [i32; 2],
    #[serde(default, skip_serializing_if = "is_false")]
    pub difference_only: bool,
    /// Layer index separating outgoing (`0..split_index`) and incoming (`split_index..`) layers.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub split_index: usize,
}

#[derive(Clone, Debug)]
struct FlipSpec {
    wipe: i32,
    reverse: bool,
    params: [i32; 2],
    mask_source: Option<String>,
    difference_only: bool,
}

struct TransitionFrame {
    duration_ms: u32,
    image_layers: Vec<ImageLayer>,
    transition: Option<TransitionEffect>,
}

/// Crossfade frames from the old composited scene to the new one.
///
/// Every frame keeps `background = None` but draws the old background at full
/// opacity, so a player never shows an empty (black) canvas between frames.
/// `t = i / (count - 1)` drives the fade: the old background stays opaque, the
/// new background fades in, old layers fade out and new layers fade in.
fn transition_frames(
    old_background: Option<&str>,
    old_layers: &[ImageLayer],
    new_background: Option<&str>,
    new_layers: &[ImageLayer],
    duration_ms: u32,
) -> Vec<TransitionFrame> {
    let count = (duration_ms / TRANSITION_FRAME_MS).clamp(2, TRANSITION_FRAME_LIMIT);
    let base = duration_ms / count;
    let mut frames = Vec::with_capacity(count as usize);
    for index in 0..count {
        let fade_in = (255 * index + (count - 1) / 2) / (count - 1);
        let fade_out = 255 - fade_in;
        let mut image_layers = Vec::new();
        if let Some(source) = old_background {
            image_layers.push(background_layer(source, 255));
        }
        if let Some(source) = new_background {
            image_layers.push(background_layer(source, fade_in as u8));
        }
        for layer in old_layers {
            let mut layer = layer.clone();
            layer.opacity = faded(layer.opacity, fade_out);
            image_layers.push(layer);
        }
        for layer in new_layers {
            let mut layer = layer.clone();
            layer.opacity = faded(layer.opacity, fade_in);
            image_layers.push(layer);
        }
        let duration_ms = if index + 1 == count {
            duration_ms - base * (count - 1)
        } else {
            base
        };
        frames.push(TransitionFrame {
            duration_ms,
            image_layers,
            transition: None,
        });
    }
    frames
}

/// Wipe/mask transition frames for `effect > 1` (or when a rule mask `source` is
/// supplied). Outgoing layers stay opaque in `0..split_index` and incoming layers
/// stay opaque in `split_index..`, while `TransitionEffect` drives the wipe/mask
/// reveal at `progress_milli` in `0..=1000`.
fn wipe_transition_frames(
    old_background: Option<&str>,
    old_layers: &[ImageLayer],
    new_background: Option<&str>,
    new_layers: &[ImageLayer],
    duration_ms: u32,
    spec: &FlipSpec,
) -> Vec<TransitionFrame> {
    if spec.wipe <= 1 && spec.mask_source.is_none() {
        return transition_frames(
            old_background,
            old_layers,
            new_background,
            new_layers,
            duration_ms,
        );
    }
    let count = (duration_ms / TRANSITION_FRAME_MS).clamp(2, TRANSITION_FRAME_LIMIT);
    let base = duration_ms / count;
    let mut base_layers = Vec::with_capacity(
        usize::from(old_background.is_some())
            + old_layers.len()
            + usize::from(new_background.is_some())
            + new_layers.len(),
    );
    if let Some(source) = old_background {
        base_layers.push(background_layer(source, 255));
    }
    base_layers.extend(old_layers.iter().cloned());
    let split_index = base_layers.len();
    if let Some(source) = new_background {
        base_layers.push(background_layer(source, 255));
    }
    base_layers.extend(new_layers.iter().cloned());

    let mut frames = Vec::with_capacity(count as usize);
    for index in 0..count {
        let progress_milli = ((1000 * index + (count - 1) / 2) / (count - 1)).min(1000) as u16;
        let duration_ms = if index + 1 == count {
            duration_ms - base * (count - 1)
        } else {
            base
        };
        frames.push(TransitionFrame {
            duration_ms,
            image_layers: base_layers.clone(),
            transition: Some(TransitionEffect {
                wipe: spec.wipe,
                progress_milli,
                reverse: spec.reverse,
                mask_source: spec.mask_source.clone(),
                params: spec.params,
                difference_only: spec.difference_only,
                split_index,
            }),
        });
    }
    frames
}

/// One entry of a Flip transition in the public timed-frame list.
fn transition_scene_frames(
    old_background: Option<&str>,
    old_layers: &[ImageLayer],
    scene: &Scene,
    duration_ms: u32,
    spec: &FlipSpec,
) -> Vec<TransitionFrame> {
    wipe_transition_frames(
        old_background,
        old_layers,
        scene.background.as_deref(),
        &scene.image_layers,
        duration_ms,
        spec,
    )
}

fn default_opacity() -> u8 {
    255
}

fn opaque(opacity: &u8) -> bool {
    *opacity == 255
}

fn deserialize_align<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    Ok(match value.as_str() {
        "center" => "center".into(),
        "right" => "right".into(),
        _ => "left".into(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LayerContent {
    Effect {
        effect: String,
        width: i32,
        height: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        color_rgb: Option<u32>,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        count: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        power: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        angle: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        amp: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        wavelen: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        scroll_x: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        scroll_y: i32,
        #[serde(default, skip_serializing_if = "is_zero_i32")]
        motion: i32,
        #[serde(default, skip_serializing_if = "is_false")]
        paused: bool,
    },
    Image {
        source: String,
        /// Selected display frame, only present for animated (multi-frame) GALs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frame: Option<u32>,
        /// Display frame count, only present for animated (multi-frame) GALs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frames: Option<u32>,
    },
    Fill {
        fill_rgb: u32,
        width: i32,
        height: i32,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TimedFrame {
    pub duration_ms: u32,
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub image_layers: Vec<ImageLayer>,
    #[serde(default)]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_layers: Option<Vec<MessageLayer>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub movies: Vec<MovieLayer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio: Vec<AudioTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub audio_events: Vec<AudioEvent>,
    #[serde(default)]
    pub audio_sequence: u64,
    /// One-shot playback IDs that must finish before the next frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wait_audio: Vec<u64>,
    /// Geometric wipe or grayscale mask transition descriptor when produced by `Flip`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionEffect>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChoiceImage {
    pub index: usize,
    pub source: String,
    pub left: i32,
    pub top: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineSpanImage {
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hover_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down_source: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub margin_left: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub margin_right: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub margin_top: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub margin_bottom: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSpan {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikeout: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ruby: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub speed_ms: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub pad_left: i32,
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub pad_right: i32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub no_height: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<InlineSpanImage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_index: Option<usize>,
}

impl MessageSpan {
    fn is_plain(&self) -> bool {
        self.color.is_none()
            && self.shadow_color.is_none()
            && self.outline_color.is_none()
            && self.font_size.is_none()
            && self.font_family.is_none()
            && !self.bold
            && !self.italic
            && !self.underline
            && !self.strikeout
            && self.ruby.is_none()
            && self.speed_ms == 0
            && self.align.is_none()
            && self.pad_left == 0
            && self.pad_right == 0
            && !self.no_height
            && self.image.is_none()
            && self.link_index.is_none()
    }

    fn same_style(&self, other: &Self) -> bool {
        self.image.is_none()
            && other.image.is_none()
            && self.ruby.is_none()
            && other.ruby.is_none()
            && self.color == other.color
            && self.shadow_color == other.shadow_color
            && self.outline_color == other.outline_color
            && self.font_size == other.font_size
            && self.font_family == other.font_family
            && self.bold == other.bold
            && self.italic == other.italic
            && self.underline == other.underline
            && self.strikeout == other.strikeout
            && self.speed_ms == other.speed_ms
            && self.align == other.align
            && self.pad_left == other.pad_left
            && self.pad_right == other.pad_right
            && self.no_height == other.no_height
            && self.link_index == other.link_index
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speaker: Option<String>,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<MessageSpan>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklogRequest {
    pub index: i32,
    pub count: i32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub cut_break: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextLinkTarget {
    pub index: usize,
    pub target: String,
    pub event: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageLayer {
    pub name: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spans: Vec<MessageSpan>,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub visible: bool,
    #[serde(flatten)]
    pub style: StageTextStyle,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTextStyle {
    pub margin_left: i32,
    pub margin_top: i32,
    pub margin_right: i32,
    pub margin_bottom: i32,
    pub font_size: i32,
    pub line_spacing: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    pub color: String,
    #[serde(deserialize_with = "deserialize_align")]
    pub align: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background_color: Option<String>,
    pub opacity: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadow_color: Option<String>,
    pub shadow_size: i32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChoiceMenu {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<i32>,
    #[serde(flatten)]
    pub style: StageTextStyle,
    #[serde(default)]
    pub rows: Vec<ChoiceMenuRow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChoiceMenuRow {
    pub row: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub checked: bool,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

fn is_zero_params(value: &[i32; 2]) -> bool {
    value[0] == 0 && value[1] == 0
}

#[derive(Debug)]
enum Script {
    Unloaded(Vec<u8>),
    Loaded(Arc<Program>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum EventOrigin {
    TextInput { root: String },
    Choice { name: String, callback: String },
    Slider { name: String },
    Link { target: String, event: String },
}

#[derive(Debug)]
struct Frame {
    path: String,
    pc: usize,
    result: String,
    args: Arc<Vec<Value>>,
    branches: Vec<(u32, bool)>,
    writing: Option<TextRun>,
    pending_callback: Option<(String, String, Vec<Value>)>,
    wait_deadline: Option<u64>,
    event_origin: Option<EventOrigin>,
}

impl Frame {
    fn new(path: String) -> Self {
        Self {
            path,
            pc: 0,
            result: String::new(),
            args: Arc::new(Vec::new()),
            branches: Vec::new(),
            writing: None,
            pending_callback: None,
            wait_deadline: None,
            event_origin: None,
        }
    }
}

#[derive(Debug)]
struct TextRun {
    command: usize,
    next: usize,
    clear_before: bool,
    wait_at_end: bool,
    target: String,
    /// Whether this page has produced visible text since the last commit.
    wrote: bool,
}

#[derive(Debug)]
struct MenuInput {
    callback: String,
    auto_scrap: bool,
    choices: Vec<String>,
    preview: Option<Arc<Vec<MenuButton>>>,
    click: String,
    hidden: Vec<bool>,
    disabled: Vec<bool>,
    checked: Vec<bool>,
    selected: Vec<bool>,
}

struct PresentedTextInput {
    root: String,
    fields: Vec<String>,
    submit: (String, String),
    cancel: Option<(String, String)>,
}

/// A standalone clickable component (a `Button`, or an image/box with an
/// OnClick callback) surfaced as a host choice while a script polls for input
/// inside a `Wait` loop, such as the slot/dice minigame.
struct PresentedButton {
    name: String,
    label: String,
    callback: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ObjectKind {
    Box,
    Image,
    Message,
    Caption,
    CgCaption,
    Button,
    Edit,
    Tile,
    Menu,
    Cinema,
    Movie,
    Particle,
    Fire,
    MapImg,
    Wave,
    Sound,
    Timer,
    Motion,
    Slider,
    Gauge,
    Scrollbar,
    Memo,
    Cabinet,
}

#[derive(Debug)]
struct Object {
    kind: ObjectKind,
    sequence: usize,
    properties: BTreeMap<usize, Value>,
    message_text: String,
    message_spans: Vec<MessageSpan>,
    indent_level: u32,
    div_align: Option<String>,
    div_pad_left: i32,
    div_pad_right: i32,
    div_no_height: bool,
}

#[derive(Debug)]
struct Motion {
    target: String,
    property: usize,
    start_value: Value,
    value: Value,
    start_ms: u64,
    deadline: u64,
    move_type: i32,
}

fn motion_start_value(object: &Object, property: usize) -> Value {
    if let Some(existing) = object
        .properties
        .get(&property)
        .filter(|value| **value != Value::Empty)
    {
        return existing.clone();
    }
    match property {
        0x0c => Value::Int(255),
        _ => Value::Int(0),
    }
}

fn ease_motion(move_type: i32, t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    match move_type {
        1 => t * t,
        2 => 1.0 - (1.0 - t) * (1.0 - t),
        3 => t * t * (3.0 - 2.0 * t),
        4 => 0.5 - 0.5 * (std::f64::consts::PI * t).cos(),
        _ => t,
    }
}

fn interpolate_motion_value(start: &Value, end: &Value, factor: f64) -> Option<Value> {
    let s = start.number().ok()?;
    let e = end.number().ok()?;
    if !s.is_finite() || !e.is_finite() {
        return None;
    }
    let current = s + (e - s) * factor;
    if matches!(end, Value::Float(_)) || matches!(start, Value::Float(_)) {
        Some(Value::Float(current))
    } else {
        Some(Value::Int(current.round() as i32))
    }
}

#[derive(Default)]
struct WaitDependencies {
    audio: BTreeMap<String, u64>,
    timed_objects: bool,
}

impl Object {
    fn is_timed(&self) -> bool {
        matches!(self.kind, ObjectKind::Motion | ObjectKind::Timer)
    }

    fn optional_number(&self, field: usize) -> Option<i32> {
        self.properties
            .get(&field)
            .filter(|value| **value != Value::Empty)
            .and_then(|value| value.integer().ok())
    }

    fn number(&self, field: usize, default: i32) -> i32 {
        self.optional_number(field).unwrap_or(default)
    }

    fn set_property(&mut self, index: usize, value: Value) {
        if self.kind == ObjectKind::Message && index == TEXT {
            self.message_text = value.string().unwrap_or_default();
            self.message_spans.clear();
            self.indent_level = 0;
            self.div_align = None;
            self.div_pad_left = 0;
            self.div_pad_right = 0;
            self.div_no_height = false;
        }
        self.properties.insert(index, value);
    }

    fn source(&self) -> Option<&str> {
        match self.properties.get(&3) {
            Some(Value::Str(path)) if !path.is_empty() => Some(path),
            _ => None,
        }
    }

    fn map_source(&self) -> Option<&str> {
        match self.properties.get(&PR_MAPSOURCE) {
            Some(Value::Str(path)) if !path.is_empty() => Some(path),
            _ => None,
        }
    }

    fn thumb_source(&self) -> Option<&str> {
        match self.properties.get(&THUMB_SOURCE) {
            Some(Value::Str(path)) if !path.is_empty() => Some(path),
            _ => None,
        }
    }

    fn parent(&self) -> &str {
        match self.properties.get(&2) {
            Some(Value::Str(name)) => name,
            _ => "",
        }
    }

    fn layer_content(
        &self,
        image_frames: &HashMap<String, u32>,
        canvas_width: i32,
        canvas_height: i32,
    ) -> Option<LayerContent> {
        match self.kind {
            ObjectKind::Image | ObjectKind::Cinema | ObjectKind::MapImg => {
                let source = if self.kind == ObjectKind::MapImg {
                    self.source().or_else(|| self.map_source())
                } else {
                    self.source()
                };
                source.map(|source| {
                    let frames = key(source)
                        .ok()
                        .and_then(|path| image_frames.get(&path).copied())
                        .unwrap_or(1);
                    let selected = self.optional_number(PR_INDEX);
                    LayerContent::Image {
                        source: source.to_owned(),
                        frame: (frames > 1)
                            .then_some(selected)
                            .flatten()
                            .map(|index| (index.max(0) as u32).min(frames - 1)),
                        frames: (frames > 1).then_some(frames),
                    }
                })
            }
            ObjectKind::Particle => {
                let width = self.number(6, canvas_width.max(1)).max(1);
                let height = self.number(7, canvas_height.max(1)).max(1);
                Some(LayerContent::Effect {
                    effect: "particle".into(),
                    width,
                    height,
                    source: self.source().map(str::to_owned),
                    color_rgb: color_rgb(self.number(9, -1) as u32),
                    count: self.number(PR_COUNT, 24).clamp(1, 256),
                    power: self.number(PR_POWER, 50),
                    angle: self.number(PR_ANGLE, 90),
                    amp: 0,
                    wavelen: 0,
                    scroll_x: 0,
                    scroll_y: 0,
                    motion: self.number(PR_PARTMOTION, 0),
                    paused: self.number(PAUSED, 0) != 0,
                })
            }
            ObjectKind::Fire => {
                let width = self.number(6, 128).max(1);
                let height = self.number(7, 160).max(1);
                Some(LayerContent::Effect {
                    effect: "fire".into(),
                    width,
                    height,
                    source: self.source().map(str::to_owned),
                    color_rgb: color_rgb(self.number(9, -1) as u32),
                    count: self.number(PR_COUNT, 20).clamp(1, 256),
                    power: self.number(PR_POWER, 60),
                    angle: self.number(PR_ANGLE, 270),
                    amp: 0,
                    wavelen: 0,
                    scroll_x: 0,
                    scroll_y: 0,
                    motion: self.number(PR_PARTMOTION, 0),
                    paused: self.number(PAUSED, 0) != 0,
                })
            }
            ObjectKind::Wave => {
                let source = self.source()?;
                let width = self.number(6, canvas_width.max(1)).max(1);
                let height = self.number(7, canvas_height.max(1)).max(1);
                Some(LayerContent::Effect {
                    effect: "wave".into(),
                    width,
                    height,
                    source: Some(source.to_owned()),
                    color_rgb: None,
                    count: 0,
                    power: 0,
                    angle: 0,
                    amp: self.number(PR_AMP, 6).clamp(0, 128),
                    wavelen: self.number(PR_WAVELEN, 32).clamp(1, 512),
                    scroll_x: self.number(PR_SCROLLX, 0),
                    scroll_y: self.number(PR_SCROLLY, 0),
                    motion: 0,
                    paused: self.number(PAUSED, 0) != 0,
                })
            }
            ObjectKind::Box => {
                let color = self.number(9, -1) as u32;
                let width = self.number(6, 0);
                let height = self.number(7, 0);
                if width <= 0 || height <= 0 {
                    return None;
                }
                let fill_rgb = color_rgb(color)?;
                Some(LayerContent::Fill {
                    fill_rgb,
                    width,
                    height,
                })
            }
            _ => None,
        }
    }
}

fn color_rgb(bgr: u32) -> Option<u32> {
    (bgr <= 0xff_ffff).then_some(((bgr & 0xff) << 16) | (bgr & 0xff00) | ((bgr >> 16) & 0xff))
}

impl StageTextStyle {
    fn from_object(object: &Object) -> Self {
        let color =
            |index| color_rgb(object.number(index, -1) as u32).map(|rgb| format!("#{rgb:06X}"));
        let margin_x = object.number(MARGIN_X, 0).max(0);
        let margin_y = object.number(MARGIN_Y, 0).max(0);
        let shadow_size = object.number(FONT_SHADOW, 0).max(0);
        Self {
            margin_left: margin_x.saturating_add(object.number(PADDING_LEFT, 0).max(0)),
            margin_top: margin_y,
            margin_right: margin_x.saturating_add(object.number(PADDING_RIGHT, 0).max(0)),
            margin_bottom: margin_y,
            font_size: object.number(FONT_HEIGHT, 24).saturating_abs().max(1),
            line_spacing: object.number(LINE_SPACE, 0).max(0),
            font_family: property_string(&object.properties, FONT_NAME)
                .ok()
                .filter(|font| !font.is_empty()),
            color: color(FONT_COLOR).unwrap_or_else(|| "#FFFFFF".into()),
            align: match object.number(H_ALIGN, 0) {
                1 => "center".into(),
                2 => "right".into(),
                _ => "left".into(),
            },
            background_color: color(9),
            opacity: object.number(0x0c, 255).clamp(0, 255) as u8,
            shadow_color: (shadow_size > 0)
                .then(|| color(FONT_SHADOW_COLOR).unwrap_or_else(|| "#000000".into())),
            shadow_size,
        }
    }
}

pub struct Vm {
    entry: String,
    scripts: HashMap<String, Script>,
    previews: HashMap<String, Result<Arc<Vec<MenuButton>>, String>>,
    image_sizes: HashMap<String, (i32, i32)>,
    image_frames: HashMap<String, u32>,
    text_resources: HashMap<String, String>,
    /// Canonical lowercase keys of every member present in the opened game archive/folder.
    archive_entries: HashSet<String>,
    /// Project title from `live.lpb`, exposed via `@Title` and restored on full Reset.
    project_title: String,
    /// Per-component IME open state (`GetImeOpened 0xA6` / `SetImeOpened 0xA7`).
    ime_opened: HashMap<String, bool>,
    /// Per-clip LiveCinema property overrides (`GetCinemaProp 0xA9` / `SetCinemaProp 0xAA`).
    cinema_props: HashMap<(String, String, usize), Value>,
    database: Database,
    history_limits: HashMap<String, i32>,
    history_formats: BTreeMap<String, String>,
    history: Vec<HistoryEntry>,
    pending_history_speaker: Option<String>,
    pending_history_text: String,
    pending_history_spans: Vec<MessageSpan>,
    pending_backlog: Option<BacklogRequest>,
    read_positions: BTreeSet<(String, u32)>,
    frame: Frame,
    calls: Vec<(Frame, Value, Value)>,
    variables: Variables,
    objects: HashMap<String, Object>,
    audio: Audio,
    scene: Scene,
    menus: HashMap<String, MenuInput>,
    presented_menu: Option<String>,
    presented_text_input: Option<PresentedTextInput>,
    presented_buttons: Option<Vec<PresentedButton>>,
    /// True when the last yield was a `Wait` that did not decrement `frame.pc`
    /// (no menu or text input was active), so a slider drag can re-evaluate
    /// that `Wait` instead of advancing past it.
    parked_at_wait: bool,
    /// True when the top-level script exited while interactive objects remain
    /// on stage, parking the VM in the LiveMaker event loop until an event fires.
    idle_event_loop: bool,
    timers: HashMap<String, u64>,
    motions: HashMap<String, Motion>,
    clock_ms: u64,
    random_state: u32,
    sequence: usize,
    /// Project settings re-applied after a full Reset.
    project_values: Vec<(String, Value)>,
    /// Non-fatal degradation diagnostics (deduplicated, replay-stable).
    warnings: Vec<String>,
    /// Screenshot requests recorded since the last yielded scene.
    pending_captures: Vec<ScreenCapture>,
    /// Virtual file copy requests recorded since the last yielded scene.
    pending_copies: Vec<FileCopy>,
    /// Native save requests recorded since the last yielded scene.
    pending_saves: Vec<SaveRequest>,
    /// Snapshots captured at `GameSave (0x26)` when a `page`/`label` resume
    /// point was compiled into the instruction.
    pending_save_snapshots: BTreeMap<i32, VmSnapshot>,
    /// Native load requests recorded since the last yielded scene.
    pending_loads: Vec<LoadRequest>,
    /// Game folder owning `livemaker-saves/native` (None outside a real game).
    game_folder: Option<PathBuf>,
    /// Optional host-private save root (`filesDir/games/<GAME_KEY>/userdata`) owning `native/`.
    /// When set, `GetSaveCaption` / `ListSaveCaption` read from here instead of `game_folder`.
    save_root: Option<PathBuf>,
    /// Number of message pages committed to the on-screen backlog.
    history_count: i32,
    /// Active TpWord hyperlinks registered for the currently displayed message layers.
    text_links: Vec<TextLinkTarget>,
    /// Whether the next resume starts from a host input event.
    input_pending: bool,
    /// False until the first scene has been produced.
    started: bool,
    /// Consecutive silent waits at the same instruction (a polling loop).
    idle_poll: Option<(String, usize, u32)>,
    failed: bool,
}

/// A variable value supplied by the host, e.g. a decoded native `save.dat`
/// snapshot. Arrays nest to mirror the engine's multi-dimensional storage.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportedValue {
    Int(i32),
    Float(f64),
    Flag(bool),
    Str(String),
    Array(Vec<ImportedValue>),
}

impl ImportedValue {
    fn into_value(self) -> Value {
        match self {
            Self::Int(value) => Value::Int(value),
            Self::Float(value) => Value::Float(value),
            Self::Flag(value) => Value::Flag(value),
            Self::Str(value) => Value::Str(value),
            Self::Array(items) => Value::Array(Arc::new(
                items.into_iter().map(ImportedValue::into_value).collect(),
            )),
        }
    }
}

impl Vm {
    /// Imports one global variable with the given engine kind (1 = int,
    /// 2 = float, 3 = flag, 4 = string). Used to restore native save state.
    pub fn import_variable(
        &mut self,
        name: &str,
        kind: u8,
        value: ImportedValue,
    ) -> Result<(), ScriptError> {
        if !(1..=4).contains(&kind) {
            return Err(fail(format!("invalid variable kind {kind}")));
        }
        self.variables
            .declare_scoped(name.to_owned(), kind, value.into_value(), 0)
    }
}

impl Vm {
    /// Starts a fresh VM at an arbitrary chart script. Used by the developer
    /// `jump` command to inspect later-game maps without replaying the story.
    pub fn start_at(&mut self, path: &str) -> Result<&Scene, ScriptError> {
        self.start_at_target(None, path, 0)
    }

    /// Resets the VM and optionally runs an initialization chart before starting
    /// `path` at `line` (0 = script start). `line` may be an instruction line or a
    /// label value; labels resolve through the compiled label table.
    pub fn start_at_target(
        &mut self,
        init: Option<&str>,
        path: &str,
        line: u32,
    ) -> Result<&Scene, ScriptError> {
        self.start_at_target_with(init, path, line, &[])
    }

    /// Like [`Vm::start_at_target`], but imports host-supplied variable state
    /// after the initialization chart runs (native save import). Imported
    /// variables are globals, so the init chart cannot overwrite them.
    pub fn start_at_target_with(
        &mut self,
        init: Option<&str>,
        path: &str,
        line: u32,
        state: &[(String, u8, ImportedValue)],
    ) -> Result<&Scene, ScriptError> {
        let path = key(path).map_err(fail)?;
        // Drop all state produced by the normal entry point so the jump starts
        // from a clean scene instead of inheriting the title menu's choices.
        self.scene = Scene::default();
        self.objects.clear();
        self.menus.clear();
        self.presented_menu = None;
        self.presented_text_input = None;
        self.presented_buttons = None;
        self.parked_at_wait = false;
        self.idle_event_loop = false;
        self.timers.clear();
        self.motions.clear();
        self.audio = Audio::default();
        self.warnings.clear();
        self.pending_captures.clear();
        self.pending_copies.clear();
        self.pending_saves.clear();
        self.pending_save_snapshots.clear();
        self.pending_loads.clear();
        self.history_count = 0;
        self.history.clear();
        self.history_formats.clear();
        self.pending_history_speaker = None;
        self.pending_history_text.clear();
        self.pending_history_spans.clear();
        self.pending_backlog = None;
        self.read_positions.clear();
        self.text_links.clear();
        self.calls.clear();
        self.started = true;
        self.input_pending = false;
        self.idle_poll = None;
        self.failed = false;
        if let Some(init) = init {
            self.frame = Frame::new(key(init).map_err(fail)?);
            let _ = self.resume();
            self.calls.clear();
        }
        for (name, kind, value) in state {
            self.import_variable(name, *kind, value.clone())?;
        }
        let program = self.program(&path)?;
        let pc = snapshot::resolve_target_pc(&program, &path, line)?;
        self.frame = Frame::new(path);
        self.frame.pc = pc;
        self.resume()
    }

    /// Snapshot captured when `GameSave (0x26)` ran for `slot` with an explicit
    /// `page`/`label` resume target during the most recent yielded scene.
    pub fn save_snapshot(&self, slot: i32) -> Option<&VmSnapshot> {
        self.pending_save_snapshots.get(&slot)
    }

    /// Returns declared global variable kinds (1=int, 2=float, 3=flag, 4=string)
    /// gathered from `live.lpb` project settings, engine defaults, and global
    /// `VarNew` instructions across loaded scripts.
    pub fn declared_variable_kinds(&mut self) -> HashMap<String, u8> {
        let mut kinds = self.variables.declared_global_kinds();
        let script_paths: Vec<String> = self.scripts.keys().cloned().collect();
        for path in script_paths {
            let Ok(program) = self.program(&path) else {
                continue;
            };
            for item in &program.instructions {
                if let Command::Declare {
                    name, kind, scope, ..
                } = &item.command
                {
                    if (*scope == 0 || *scope == 3) && (1..=4).contains(kind) {
                        kinds.entry(name.clone()).or_insert(*kind);
                    }
                }
            }
        }
        kinds
    }

    /// Discovers startup initialization charts called by the project's entry
    /// script before the first interactive wait/text yield, without hardcoding
    /// game-specific filenames.
    pub fn startup_init_charts(&mut self) -> Vec<String> {
        let entry = self.entry.clone();
        let Ok(program) = self.program(&entry) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        for item in &program.instructions {
            match &item.command {
                Command::Call { target, .. } => {
                    if !target.path.is_empty() {
                        if let Ok(normalized) = key(&target.path) {
                            if normalized != entry
                                && self.scripts.contains_key(&normalized)
                                && !found.contains(&normalized)
                            {
                                found.push(normalized);
                            }
                        }
                    }
                }
                Command::Wait { .. } | Command::Text { .. } | Command::Menu(_) => break,
                _ => {}
            }
        }
        found
    }

    pub fn new(entry: &str) -> Result<Self, ScriptError> {
        let entry = key(entry).map_err(fail)?;
        let mut variables = Variables::default();
        init_variables(&mut variables)?;
        Ok(Self {
            entry: entry.clone(),
            scripts: HashMap::new(),
            previews: HashMap::new(),
            image_sizes: HashMap::new(),
            image_frames: HashMap::new(),
            text_resources: HashMap::new(),
            archive_entries: HashSet::new(),
            project_title: String::new(),
            ime_opened: HashMap::new(),
            cinema_props: HashMap::new(),
            database: Database::default(),
            history_limits: HashMap::new(),
            history_formats: BTreeMap::new(),
            history: Vec::new(),
            pending_history_speaker: None,
            pending_history_text: String::new(),
            pending_history_spans: Vec::new(),
            pending_backlog: None,
            read_positions: BTreeSet::new(),
            frame: Frame::new(entry),
            calls: Vec::new(),
            variables,
            objects: HashMap::new(),
            audio: Audio::default(),
            scene: Scene::default(),
            menus: HashMap::new(),
            presented_menu: None,
            presented_text_input: None,
            presented_buttons: None,
            parked_at_wait: false,
            idle_event_loop: false,
            timers: HashMap::new(),
            motions: HashMap::new(),
            clock_ms: 0,
            random_state: 1,
            sequence: 0,
            project_values: Vec::new(),
            warnings: Vec::new(),
            pending_captures: Vec::new(),
            pending_copies: Vec::new(),
            pending_saves: Vec::new(),
            pending_save_snapshots: BTreeMap::new(),
            pending_loads: Vec::new(),
            game_folder: None,
            save_root: None,
            history_count: 0,
            text_links: Vec::new(),
            input_pending: false,
            started: false,
            idle_poll: None,
            failed: false,
        })
    }

    /// Record a non-fatal diagnostic once. Messages carry no timestamps so input
    /// history replay produces byte-identical scenes.
    fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        if self.warnings.len() < WARNING_LIMIT
            && !self.warnings.iter().any(|existing| *existing == message)
        {
            self.warnings.push(message);
        }
    }

    /// Point the native save bridge at the game folder that owns
    /// `livemaker-saves/native` (set by `GameSession::open`).
    pub fn set_game_folder(&mut self, folder: &Path) {
        self.game_folder = Some(folder.to_owned());
    }

    /// Override the native save bridge root (used by Android host private storage
    /// so the game directory stays strictly read-only).
    pub fn set_save_root(&mut self, save_root: &Path) {
        self.save_root = Some(save_root.to_owned());
    }

    pub fn insert_preview_menu(
        &mut self,
        path: &str,
        buttons: Result<Vec<MenuButton>, String>,
    ) -> Result<(), ScriptError> {
        let path = key(path).map_err(fail)?;
        if self.previews.contains_key(&path) {
            return Err(fail(format!("duplicate preview menu {path:?}")));
        }
        self.previews.insert(path, buttons.map(Arc::new));
        Ok(())
    }

    pub fn insert_image_size(
        &mut self,
        path: &str,
        width: i32,
        height: i32,
    ) -> Result<(), ScriptError> {
        if width <= 0 || height <= 0 {
            return Err(fail("invalid image size"));
        }
        self.image_sizes
            .insert(key(path).map_err(fail)?, (width, height));
        Ok(())
    }

    /// Register the display frame count of an image member (1 = static).
    pub fn insert_image_frames(&mut self, path: &str, frames: u32) -> Result<(), ScriptError> {
        if frames == 0 {
            return Err(fail("invalid image frame count"));
        }
        self.image_frames.insert(key(path).map_err(fail)?, frames);
        Ok(())
    }

    /// Record a canonical archive/project member path so `FileExists (0x47)` can
    /// query any asset type (scripts, menus, images, audio, movies, data files).
    pub fn insert_archive_entry(&mut self, canonical_path: &str) {
        self.archive_entries.insert(canonical_path.to_owned());
    }

    /// Expose the project's title from `live.lpb` through LiveNovel's `@Title` variable.
    pub fn set_project_title(&mut self, title: &str) -> Result<(), ScriptError> {
        self.project_title = title.to_owned();
        self.variables
            .assign("@Title".into(), Value::Str(title.to_owned()))
    }

    pub fn set_project_value(
        &mut self,
        name: &str,
        value: ProjectValue,
    ) -> Result<(), ScriptError> {
        let value = match value {
            ProjectValue::Int(value) => Value::Int(value),
            ProjectValue::Float(value) => Value::Float(value),
            ProjectValue::Flag(value) => Value::Flag(value),
            ProjectValue::String(value) => Value::Str(value),
        };
        match self
            .project_values
            .iter_mut()
            .find(|(existing, _)| existing == name)
        {
            Some((_, stored)) => *stored = value.clone(),
            None => self.project_values.push((name.to_owned(), value.clone())),
        }
        self.variables.assign(name.into(), value)
    }

    pub fn set_screen_size(&mut self, width: i32, height: i32) -> Result<(), ScriptError> {
        self.scene.canvas_width = width;
        self.scene.canvas_height = height;
        self.variables
            .assign("@ScrWidth".into(), Value::Int(width))?;
        self.variables
            .assign("@ScrHeight".into(), Value::Int(height))
    }

    pub fn insert_text_resource(&mut self, path: &str, bytes: &[u8]) -> Result<(), ScriptError> {
        let path = key(path).map_err(fail)?;
        // Text tables may be Unicode or Windows-932.
        let (encoding, offset) =
            encoding_rs::Encoding::for_bom(bytes).unwrap_or((encoding_rs::SHIFT_JIS, 0));
        let text = encoding.decode(&bytes[offset..]).0.into_owned();
        self.text_resources.insert(path, text);
        Ok(())
    }

    /// Store the compiled bytes. Decode a script when control flow first reaches it.
    pub fn insert_script(&mut self, path: &str, bytes: &[u8]) -> Result<(), ScriptError> {
        let path = key(path).map_err(fail)?;
        if self.scripts.contains_key(&path) {
            return Err(fail(format!("duplicate compiled script {path:?}")));
        }
        self.scripts
            .insert(path, Script::Unloaded(bytes.to_owned()));
        Ok(())
    }

    /// Run from the current instruction to the next dialogue, choice, or end.
    pub fn advance(&mut self, choice: Option<usize>) -> Result<&Scene, ScriptError> {
        if self.failed {
            return Err(fail("script execution previously failed"));
        }
        if self.scene.finished {
            return Err(fail("script execution has ended"));
        }
        if self.scene.text_input.is_some() {
            return Err(fail("text input is required for the current scene"));
        }
        match (self.scene.choices.is_empty(), choice) {
            (true, None) => {}
            (false, Some(index)) if index < self.scene.choices.len() => {
                if let Err(error) = self.choose(index) {
                    self.failed = true;
                    return Err(error);
                }
            }
            _ => return Err(fail("unexpected input for the current scene")),
        }
        self.input_pending = self.started;
        self.resume()
    }

    pub fn submit_text(&mut self, fields: Option<&[String]>) -> Result<&Scene, ScriptError> {
        let input = self
            .presented_text_input
            .as_ref()
            .ok_or_else(|| fail("no active text input"))?;
        let (sender, callback) = match fields {
            Some(fields) => {
                if fields.len() != input.fields.len()
                    || fields.iter().any(|field| field.len() > TEXT_INPUT_LIMIT)
                {
                    return Err(fail("invalid text input fields"));
                }
                input.submit.clone()
            }
            None => input
                .cancel
                .clone()
                .ok_or_else(|| fail("text input cannot be cancelled"))?,
        };
        let input = self.presented_text_input.take().unwrap();
        if let Some(fields) = fields {
            for (name, value) in input.fields.iter().zip(fields) {
                self.objects
                    .get_mut(name)
                    .unwrap()
                    .properties
                    .insert(TEXT, Value::Str(value.clone()));
            }
        }
        self.scene.text_input = None;
        if let Err(error) = self.invoke_event(
            EventOrigin::TextInput { root: input.root },
            &callback,
            &sender,
            Vec::new(),
        ) {
            self.failed = true;
            return Err(error);
        }
        self.input_pending = self.started;
        self.resume()
    }

    /// Updates a visible `Slider` or `Scrollbar` value and triggers its
    /// `OnNotify` (0x22) / `OnRelease` (0x89) callback if configured.
    pub fn set_slider(&mut self, name: &str, value: i32) -> Result<&Scene, ScriptError> {
        if self.failed {
            return Err(fail("script execution previously failed"));
        }
        if self.scene.finished {
            return Err(fail("script execution has ended"));
        }
        if self.scene.text_input.is_some() {
            return Err(fail("text input is required for the current scene"));
        }
        let (clamped, notify, release) = {
            let object = self
                .objects
                .get(name)
                .filter(|object| {
                    matches!(object.kind, ObjectKind::Slider | ObjectKind::Scrollbar)
                        && visible_on_primary(&self.objects, name)
                })
                .ok_or_else(|| fail(format!("slider {name:?} is not available")))?;
            let min = object.number(MIN_VALUE, 0);
            let max = object.number(MAX_VALUE, 100);
            let clamped = if max >= min {
                value.clamp(min, max)
            } else {
                min
            };
            let notify = property_string(&object.properties, TIMER_CALLBACK).unwrap_or_default();
            let release = property_string(&object.properties, ON_RELEASE).unwrap_or_default();
            (clamped, notify, release)
        };
        self.objects
            .get_mut(name)
            .unwrap()
            .set_property(CURRENT_VALUE, Value::Int(clamped));
        if self.parked_at_wait && self.frame.pc > 0 {
            self.frame.pc -= 1;
            self.parked_at_wait = false;
        }
        let origin = EventOrigin::Slider {
            name: name.to_owned(),
        };
        let args = vec![Value::Int(clamped)];
        let callback_result = if !notify.is_empty() && !release.is_empty() {
            self.frame.pending_callback = Some((release, name.to_owned(), args.clone()));
            self.invoke_event(origin, &notify, name, args)
        } else if !notify.is_empty() {
            self.invoke_event(origin, &notify, name, args)
        } else if !release.is_empty() {
            self.invoke_event(origin, &release, name, args)
        } else {
            Ok(())
        };
        if let Err(error) = callback_result {
            self.failed = true;
            return Err(error);
        }
        self.input_pending = self.started;
        self.resume()
    }

    /// Activates a clickable TpWord hyperlink (`Scene::text_links[index]`).
    pub fn activate_link(&mut self, index: usize) -> Result<&Scene, ScriptError> {
        if self.failed {
            return Err(fail("script execution previously failed"));
        }
        if self.scene.finished {
            return Err(fail("script execution has ended"));
        }
        if self.scene.text_input.is_some() {
            return Err(fail("text input is required for the current scene"));
        }
        let link = self
            .text_links
            .iter()
            .find(|item| item.index == index)
            .cloned()
            .ok_or_else(|| fail(format!("text link {index} is not available")))?;
        let spec = self
            .objects
            .get(&link.target)
            .map(|object| {
                // LiveNovel <A> links dispatch PR_ONLINK (0x2F), falling back to PR_ONNOTIFY (0x22).
                let on_link = property_string(&object.properties, 0x2f)?;
                if !on_link.is_empty() {
                    Ok(on_link)
                } else {
                    property_string(&object.properties, 0x22)
                }
            })
            .transpose()?
            .unwrap_or_default();
        if self.parked_at_wait && self.frame.pc > 0 {
            self.frame.pc -= 1;
            self.parked_at_wait = false;
        }
        let origin = EventOrigin::Link {
            target: link.target.clone(),
            event: link.event.clone(),
        };
        let callback_result = if !spec.is_empty() {
            let args = link
                .event
                .trim_start_matches('\x01')
                .split_terminator("\r\n")
                .map(|arg| Value::Str(arg.to_owned()))
                .collect();
            self.invoke_event(origin, &spec, &link.target, args)
        } else if !link.event.is_empty() {
            self.invoke_event(origin, &link.event, &link.target, Vec::new())
        } else {
            Ok(())
        };
        if let Err(error) = callback_result {
            self.failed = true;
            return Err(error);
        }
        self.input_pending = self.started;
        self.resume()
    }

    /// Surface a host tap/advance through the system input variables that the
    /// game's event loops poll, mirroring one LiveMaker input frame.
    fn begin_input_frame(&mut self) -> Result<(), ScriptError> {
        for name in ["@KeyPush", "@LPush", "@RPush"] {
            self.variables
                .assign(name.to_owned(), Value::Array(Arc::new(vec![Value::Int(1)])))?;
        }
        self.variables.assign("@LClick".to_owned(), Value::Int(1))?;
        Ok(())
    }

    fn end_input_frame(&mut self) -> Result<(), ScriptError> {
        for name in [
            "@KeyPush",
            "@KeyClick",
            "@KeyRepeat",
            "@LPush",
            "@RPush",
            "@WheelUp",
            "@WheelDown",
        ] {
            self.variables
                .assign(name.to_owned(), Value::Array(Arc::new(Vec::new())))?;
        }
        self.variables.assign("@LClick".to_owned(), Value::Int(0))?;
        self.variables.assign("@RClick".to_owned(), Value::Int(0))?;
        Ok(())
    }

    fn resume(&mut self) -> Result<&Scene, ScriptError> {
        let was_parked = self.parked_at_wait;
        let had_movies = !self.scene.movies.is_empty();
        self.scene.timed_frames.clear();
        self.pending_save_snapshots.clear();
        self.presented_buttons = None;
        self.parked_at_wait = false;
        let input = self.input_pending;
        self.input_pending = false;
        if input
            && had_movies
            && (was_parked
                || (self.frame.writing.is_none()
                    && self.presented_menu.is_none()
                    && self.presented_text_input.is_none()))
        {
            self.complete_non_looping_movies();
        }
        if input {
            self.begin_input_frame()?;
        }
        let result = self.run();
        if input {
            self.end_input_frame()?;
        }
        if let Err(error) = result {
            self.failed = true;
            return Err(error);
        }
        self.started = true;
        self.update_background();
        self.update_messages();
        self.update_sliders();
        self.update_movies();
        if self.scene.finished {
            self.audio.stop_all();
            self.scene.movies.clear();
        }
        self.scene.audio = self.audio.loops();
        self.scene.audio_events = std::mem::take(&mut self.audio.events);
        self.scene.audio_sequence = self.audio.sequence;
        // Capture/copy requests belong to exactly one yielded scene: hand them over
        // and clear them so a replayed advance does not repeat them.
        self.scene.captures = std::mem::take(&mut self.pending_captures);
        self.scene.file_copies = std::mem::take(&mut self.pending_copies);
        self.scene.save_requests = std::mem::take(&mut self.pending_saves);
        self.scene.load_requests = std::mem::take(&mut self.pending_loads);
        self.scene.backlog_request = self.pending_backlog.take();
        let history_start = self.history.len().saturating_sub(HISTORY_SCENE_LIMIT);
        self.scene.history = self.history[history_start..].to_vec();
        self.scene.warnings = self.warnings.clone();
        Ok(&self.scene)
    }

    fn program(&mut self, path: &str) -> Result<Arc<Program>, ScriptError> {
        let warnings = {
            let script = self
                .scripts
                .get_mut(path)
                .ok_or_else(|| fail(format!("missing compiled script {path:?}")))?;
            if let Script::Unloaded(bytes) = script {
                let mut program =
                    Program::parse(bytes).map_err(|err| fail(format!("{path}: {err}")))?;
                let warnings = std::mem::take(&mut program.warnings);
                *script = Script::Loaded(Arc::new(program));
                Some(warnings)
            } else {
                None
            }
        };
        if let Some(warnings) = warnings {
            for warning in warnings {
                self.warn(warning);
            }
        }
        match self.scripts.get(path) {
            Some(Script::Loaded(program)) => Ok(Arc::clone(program)),
            _ => unreachable!(),
        }
    }

    fn run(&mut self) -> Result<(), ScriptError> {
        for _ in 0..STEP_LIMIT {
            let path = self.frame.path.clone();
            let program = self.program(&path)?;
            if let Some((callback, sender, args)) = self.frame.pending_callback.take() {
                self.invoke(&callback, &sender, args)?;
                continue;
            }
            if let Some(run) = self.frame.writing.take() {
                let instruction = &program.instructions[run.command];
                let Command::Text { text, .. } = &instruction.command else {
                    unreachable!()
                };
                if self
                    .write(run, text)
                    .map_err(|err| instruction_error(&path, instruction, err))?
                {
                    return Ok(());
                }
                continue;
            }
            let Some(instruction) = program.instructions.get(self.frame.pc) else {
                self.return_from_script()?;
                if self.scene.finished || self.idle_event_loop {
                    return Ok(());
                }
                continue;
            };
            self.frame.pc += 1;
            self.frame
                .branches
                .retain(|(indent, _)| *indent <= instruction.indent);
            if !matches!(instruction.command, Command::ElseIf(_) | Command::Else) {
                self.frame
                    .branches
                    .retain(|(indent, _)| *indent < instruction.indent);
            }
            if instruction.muted
                || self
                    .frame
                    .branches
                    .iter()
                    .any(|(indent, taken)| *indent < instruction.indent && !taken)
            {
                continue;
            }
            let yielded = self
                .execute(instruction)
                .map_err(|err| instruction_error(&path, instruction, err))?;
            if yielded || self.scene.finished || self.idle_event_loop {
                return Ok(());
            }
        }
        let path = self.frame.path.clone();
        let program = self.program(&path)?;
        let instruction = program.instructions.get(self.frame.pc);
        let message = fail(format!(
            "{STEP_LIMIT} instructions executed without yielding a scene"
        ));
        Err(match instruction {
            Some(instruction) => instruction_error(&path, instruction, message),
            None => message,
        })
    }

    fn eval(&mut self, expression: &Expression) -> Result<Value, ScriptError> {
        self.eval_for_wait(expression, &mut WaitDependencies::default())
    }

    fn eval_for_wait(
        &mut self,
        expression: &Expression,
        dependencies: &mut WaitDependencies,
    ) -> Result<Value, ScriptError> {
        let objects = &mut self.objects;
        let audio = &mut self.audio;
        let menus = &mut self.menus;
        let timers = &mut self.timers;
        let motions = &mut self.motions;
        let presented_menu = &mut self.presented_menu;
        let calls = &mut self.calls;
        let sequence = &mut self.sequence;
        let scripts = &self.scripts;
        let previews = &self.previews;
        let archive_entries = &self.archive_entries;
        let ime_opened = &mut self.ime_opened;
        let cinema_props = &mut self.cinema_props;
        let text = &self.scene.text;
        let resources = &self.text_resources;
        let database = &mut self.database;
        let images = &self.image_sizes;
        let image_frames = &self.image_frames;
        let canvas_width = self.scene.canvas_width;
        let canvas_height = self.scene.canvas_height;
        let suppressed_root = self
            .presented_text_input
            .as_ref()
            .map(|input| input.root.as_str());
        let history_limits = &mut self.history_limits;
        let random_state = &mut self.random_state;
        let pending_captures = &mut self.pending_captures;
        let pending_copies = &mut self.pending_copies;
        let game_folder = self.game_folder.as_deref();
        let save_root = self.save_root.as_deref();
        let history_count = self.history_count;
        let mut stack_changed = false;
        let mut notes: Vec<String> = Vec::new();
        let result =
            self.variables
                .evaluate(expression, &mut |opcode, args| match (opcode, args) {
                    (0x02, [name, property]) => {
                        let name = name.string()?;
                        let index = property_index(property)?;
                        dependencies.timed_objects |=
                            objects.get(&name).is_some_and(Object::is_timed);
                        if index == PLAYING {
                            if let Some(id) = audio.one_shot_id(&name) {
                                dependencies.audio.insert(name.clone(), id);
                            }
                        }
                        Ok(object_value(objects, audio, images, &name, index, text))
                    }
                    (0x13, [name]) => {
                        let name = name.string()?;
                        dependencies.timed_objects |=
                            objects.get(&name).is_some_and(Object::is_timed);
                        if let Some(id) = audio.one_shot_id(&name).filter(|_| {
                            objects
                                .get(&name)
                                .is_some_and(|object| object.number(AUTOSCRAP, 0) != 0)
                        }) {
                            dependencies.audio.insert(name.clone(), id);
                        }
                        Ok(Value::Flag(objects.contains_key(&name)))
                    }
                    (0x1a, [limit]) => {
                        let limit = limit.integer()?.max(0) as u32;
                        // A seeded generator makes input-history replay repeatable.
                        *random_state = random_state.wrapping_mul(1664525).wrapping_add(1013904223);
                        Ok(Value::Int(
                            ((u64::from(*random_state) * u64::from(limit)) >> 32) as i32,
                        ))
                    }
                    (0x45, [name]) => {
                        let name = name.string()?;
                        let exists = objects.contains_key(&name);
                        Ok(Value::Flag(exists && on_primary(objects, &name)))
                    }
                    (0x9a, [name]) => {
                        let name = name.string()?;
                        Ok(Value::Flag(in_cabinet(objects, &name)))
                    }
                    (0x20, filters) => {
                        let kind_filter = filters
                            .first()
                            .map(Value::integer)
                            .transpose()?
                            .unwrap_or(0);
                        let parent = filters.get(1).map(Value::string).transpose()?;
                        let recursive = filters
                            .get(2)
                            .map(Value::truth)
                            .transpose()?
                            .unwrap_or(false);
                        let mut listed: Vec<_> = objects
                            .iter()
                            .filter(|(name, object)| {
                                compo_matches_type(object.kind, kind_filter)
                                    && parent.as_deref().is_none_or(|parent| {
                                        parent == "ALL"
                                            || object.parent() == parent
                                            || (recursive && has_ancestor(objects, name, parent))
                                    })
                            })
                            .collect();
                        listed.sort_unstable_by_key(|(_, object)| object.sequence);
                        Ok(Value::Array(Arc::new(
                            listed
                                .into_iter()
                                .map(|(name, _)| Value::Str(name.clone()))
                                .collect(),
                        )))
                    }
                    (0x21..=0x24, [name, offset]) => {
                        let (left, top) = object_position(objects, &name.string()?, 0);
                        let position = if opcode & 1 == 1 { left } else { top };
                        let offset = offset.integer()?;
                        Ok(Value::Int(if opcode <= 0x22 {
                            offset.saturating_sub(position)
                        } else {
                            offset.saturating_add(position)
                        }))
                    }
                    (0x47, [path]) => {
                        let path = key(&path.string()?).map_err(fail)?;
                        Ok(Value::Flag(
                            archive_entries.contains(&path)
                                || resources.contains_key(&path)
                                || images.contains_key(&path)
                                || scripts.contains_key(&path)
                                || previews.contains_key(&path),
                        ))
                    }
                    (0x48, [path]) => {
                        let path = key(&path.string()?).map_err(fail)?;
                        Ok(resources
                            .get(&path)
                            .cloned()
                            .map_or(Value::Empty, Value::Str))
                    }
                    (0x83 | 0x8c | 0x91 | 0x92, [name, choice]) => {
                        let name = name.string()?;
                        let menu = menus.get(&name);
                        let index = menu.and_then(|menu| menu_choice_index(menu, choice));
                        let choice = menu.zip(index);
                        Ok(match opcode {
                            0x83 => Value::Flag(
                                choice.is_some_and(|(menu, index)| !menu.disabled[index]),
                            ),
                            0x8c => {
                                Value::Flag(choice.is_some_and(|(menu, index)| !menu.hidden[index]))
                            }
                            0x92 => Value::Flag(
                                choice.is_some_and(|(menu, index)| {
                                    menu.selected.get(index).copied().unwrap_or(false)
                                }),
                            ),
                            _ => Value::Int(
                                choice
                                    .and_then(|(menu, index)| menu.preview.as_ref()?.get(index))
                                    .map_or(0, |button| button.group),
                            ),
                        })
                    }
                    (0x84 | 0x8d | 0x93, [name, choice, flag]) => {
                        let name = name.string()?;
                        let flag = flag.truth()?;
                        if let Some(menu) = menus.get_mut(&name) {
                            if let Some(index) = menu_choice_index(menu, choice) {
                                match opcode {
                                    0x84 => menu.disabled[index] = !flag,
                                    0x8d => menu.hidden[index] = !flag,
                                    0x93 => {
                                        if menu.selected.len() <= index {
                                            menu.selected.resize(menu.choices.len(), false);
                                        }
                                        menu.selected[index] = flag;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        Ok(Value::Flag(flag))
                    }
                    (0xa3, [name, index]) => {
                        let name = name.string()?;
                        let index = index.integer()? as usize;
                        Ok(Value::Str(
                            menus
                                .get(&name)
                                .and_then(|menu| menu.choices.get(index))
                                .cloned()
                                .unwrap_or_default(),
                        ))
                    }
                    // SetProp: same semantics as the 0x12 command (including PR_NAME rename).
                    (0x03, [name, property, value]) => {
                        let name = name.string()?;
                        let property = property_index(property)?;
                        if property == 1 {
                            if !objects.contains_key(&name) {
                                return Ok(Value::Flag(false));
                            }
                            let new_name = value.string()?;
                            if !new_name.is_empty() && new_name != name {
                                rename_object_maps(
                                    objects,
                                    menus,
                                    timers,
                                    motions,
                                    audio,
                                    presented_menu,
                                    &name,
                                    new_name,
                                );
                            }
                            return Ok(Value::Flag(true));
                        }
                        let Some(object) = objects.get_mut(&name) else {
                            return Ok(Value::Flag(false));
                        };
                        // Only sound properties coerce the value eagerly; other
                        // properties may legitimately hold strings or Flags.
                        if object.kind == ObjectKind::Sound {
                            match property {
                                VOLUME => audio.set_volume(&name, volume_percent(value.integer()?)),
                                REPEAT => audio.set_repeat(&name, value.truth()?),
                                _ => {}
                            }
                        }
                        object.set_property(property, value.clone());
                        Ok(Value::Flag(true))
                    }
                    // DeleteStack(index): remove one call stack entry (0..@StackCount-1).
                    (0x9d, [index]) => {
                        let idx = index.integer()?;
                        if idx >= 0 && (idx as usize) < calls.len() {
                            calls.remove(idx as usize);
                            stack_changed = true;
                            Ok(Value::Flag(true))
                        } else {
                            Ok(Value::Flag(false))
                        }
                    }
                    // CreateObject(compoType, name[, parent]): dynamically create a stage component.
                    (0xa1, [kind_val, name_val, rest @ ..]) if rest.len() <= 1 => {
                        let name = name_val.string()?;
                        if name.is_empty() {
                            return Ok(Value::Flag(false));
                        }
                        let Some(kind) = object_kind_from_value(kind_val)? else {
                            notes.push(format!("CreateObject: unsupported component type {kind_val:?}"));
                            return Ok(Value::Flag(false));
                        };
                        let parent = rest
                            .first()
                            .map(Value::string)
                            .transpose()?
                            .unwrap_or_default();
                        let mut props = BTreeMap::new();
                        props.insert(1, Value::Str(name.clone()));
                        if !parent.is_empty() {
                            props.insert(2, Value::Str(parent));
                        }
                        props.insert(0x30, Value::Flag(true));
                        *sequence += 1;
                        objects.insert(
                            name,
                            Object {
                                kind,
                                sequence: *sequence,
                                properties: props,
                                message_text: String::new(),
                                message_spans: Vec::new(),
                                indent_level: 0,
                                div_align: None,
                                div_pad_left: 0,
                                div_pad_right: 0,
                                div_no_height: false,
                            },
                        );
                        Ok(Value::Flag(true))
                    }
                    // DeleteObject(name): dynamically remove a component and its children.
                    (0xa2, [name]) => {
                        let name = name.string()?;
                        let existed = objects.contains_key(&name);
                        if existed {
                            remove_object_maps(objects, menus, timers, motions, audio, &name);
                        }
                        Ok(Value::Flag(existed))
                    }
                    // GetImeOpened(name) / SetImeOpened(name, open)
                    (0xa6, [name]) => {
                        let name = name.string()?;
                        Ok(Value::Flag(ime_opened.get(&name).copied().unwrap_or(false)))
                    }
                    (0xa7, [name, open]) => {
                        let name = name.string()?;
                        let open = open.truth()?;
                        ime_opened.insert(name, open);
                        Ok(Value::Flag(open))
                    }
                    // Alert(message): record diagnostic without aborting playback.
                    (0xa8, [message]) => {
                        notes.push(format!("Alert: {}", message.string()?));
                        Ok(Value::Flag(true))
                    }
                    // GetCinemaProp(cinema, clip, prop) / SetCinemaProp(cinema, clip, prop, val)
                    (0xa9, [cinema, clip, prop]) => {
                        let cinema = cinema.string()?;
                        let clip = clip.string()?;
                        let prop_idx = property_index(prop)?;
                        if let Some(val) = cinema_props.get(&(cinema.clone(), clip, prop_idx)) {
                            Ok(val.clone())
                        } else {
                            Ok(object_value(objects, audio, images, &cinema, prop_idx, text))
                        }
                    }
                    (0xaa, [cinema, clip, prop, value]) => {
                        let cinema = cinema.string()?;
                        let clip = clip.string()?;
                        let prop_idx = property_index(prop)?;
                        cinema_props.insert((cinema, clip, prop_idx), value.clone());
                        Ok(Value::Flag(true))
                    }
                    // Menu check state (0x18 GetCheck / 0x19 SetCheck).
                    (0x18, [name, choice]) => {
                        let name = name.string()?;
                        let checked = menus
                            .get(&name)
                            .and_then(|menu| menu_choice_index(menu, choice))
                            .and_then(|index| menus.get(&name).map(|menu| menu.checked[index]))
                            .unwrap_or(false);
                        Ok(Value::Flag(checked))
                    }
                    (0x19, [name, choice, flag]) => {
                        let name = name.string()?;
                        let flag = flag.truth()?;
                        if let Some(menu) = menus.get_mut(&name) {
                            if let Some(index) = menu_choice_index(menu, choice) {
                                menu.checked[index] = flag;
                            }
                        }
                        Ok(Value::Flag(flag))
                    }
                    (0x2f, [name, choice]) => {
                        let name = name.string()?;
                        let index = menus
                            .get(&name)
                            .and_then(|menu| menu_choice_index(menu, choice));
                        Ok(Value::Int(index.map_or(-1, |index| index as i32)))
                    }
                    // GetHistoryCount: number of message pages committed so far.
                    (0x8e, [] | [_]) => Ok(Value::Int(history_count)),
                    (0x8f, [name]) => Ok(Value::Int(
                        history_limits.get(&name.string()?).copied().unwrap_or(0),
                    )),
                    (0x90, [name, count]) => {
                        let count = count.integer()?.max(0);
                        history_limits.insert(name.string()?, count);
                        Ok(Value::Int(count))
                    }
                    // SaveScreen/CopyFile are handled by the host as virtual assets:
                    // the request is attached to the next yielded scene and the host
                    // captures its currently displayed stage or copies the named file.
                    (0x89, args) => match screen_capture_request(args) {
                        Ok(mut request) => {
                            if request.back {
                                request.back_frame = capture_back_frame(
                                    objects,
                                    image_frames,
                                    suppressed_root,
                                    canvas_width,
                                    canvas_height,
                                );
                            }
                            pending_captures.push(request);
                            Ok(Value::Flag(true))
                        }
                        Err(message) => {
                            notes.push(message);
                            Ok(Value::Flag(false))
                        }
                    },
                    (0x9e, args) => match file_copy_request(args) {
                        Ok(request) => {
                            pending_copies.push(request);
                            Ok(Value::Flag(true))
                        }
                        Err(message) => {
                            notes.push(message);
                            Ok(Value::Flag(false))
                        }
                    },
                    // Desktop/system functions that cannot work in this runtime degrade
                    // to a warning plus a safe return value instead of killing the scene.
                    (0x87, _) => {
                        notes.push("OpenUrl (0x87) is not supported; URL ignored".to_string());
                        Ok(Value::Empty)
                    }
                    (0x7d, _) => {
                        notes.push("SetWallPaper (0x7D) is not supported; ignored".to_string());
                        Ok(Value::Flag(false))
                    }
                    // Native save bridge: the caption of an original save slot.
                    // An empty caption marks an unused slot, which is how the
                    // load menu decides whether an entry can be selected.
                    (0x1b, [slot]) => {
                        let slot = save_slot_number(slot).unwrap_or(-1);
                        let caption = if save_root.is_some() {
                            read_caption_from_save_root(save_root, slot)
                        } else {
                            read_caption(game_folder, slot)
                        };
                        Ok(Value::Str(caption))
                    }
                    (0x1b, _) => {
                        notes.push(
                            "GetSaveCaption (0x1B) expects one slot number; treated as empty"
                                .to_string(),
                        );
                        Ok(Value::Str(String::new()))
                    }
                    // ListSaveCaption(NoArray, CapArray): return `[slot, caption]`
                    // pairs for the expression evaluator to write into both output
                    // variables and yield the number of used slots.
                    (0x86, _) => {
                        let entries = (0..LISTED_SLOTS)
                            .filter_map(|slot| {
                                let caption = if save_root.is_some() {
                                    read_caption_from_save_root(save_root, slot)
                                } else {
                                    read_caption(game_folder, slot)
                                };
                                (!caption.is_empty()).then(|| {
                                    Value::Array(Arc::new(vec![
                                        Value::Int(slot),
                                        Value::Str(caption),
                                    ]))
                                })
                            })
                            .collect();
                        Ok(Value::Array(Arc::new(entries)))
                    }
                    (0x94..=0x96, _) => {
                        notes.push("File dialogs (0x94-0x96) are not supported; ignored".to_string());
                        Ok(Value::Flag(false))
                    }
                    _ => match database.evaluate(opcode, args, resources)? {
                        Some(value) => Ok(value),
                        None => {
                            notes.push(format!(
                                "unsupported expression function {opcode:#04x} with {} operands; \
                                 treated as an empty value",
                                args.len()
                            ));
                            Ok(Value::Empty)
                        }
                    },
                });
        if stack_changed {
            let count = self.calls.len() as i32;
            let _ = self
                .variables
                .assign("@StackCount".into(), Value::Int(count));
        }
        notes.extend(self.variables.take_pending());
        for note in notes {
            self.warn(note);
        }
        result
    }

    fn condition(&mut self, expression: &Expression, default: bool) -> Result<bool, ScriptError> {
        if expression.0.is_empty() {
            return Ok(default);
        }
        self.eval(expression)?.truth()
    }

    fn eval_string(&mut self, expression: &Expression) -> Result<String, ScriptError> {
        self.eval(expression)?.string()
    }

    fn execute(&mut self, instruction: &Instruction) -> Result<bool, ScriptError> {
        match &instruction.command {
            Command::If(expression) => {
                let matches = self.condition(expression, false)?;
                self.frame.branches.push((instruction.indent, matches));
                if !matches {
                    self.skip_block(instruction.indent)?;
                }
            }
            Command::ElseIf(expression) => self.branch(instruction.indent, Some(expression))?,
            Command::Else => self.branch(instruction.indent, None)?,
            Command::Label(_) | Command::Comment => {}
            Command::Jump(target, condition) => {
                if self.condition(condition, true)? {
                    let destination = self.destination(target)?;
                    self.frame.path = destination.0;
                    self.frame.pc = destination.1;
                    self.frame.branches.clear();
                }
            }
            Command::Call {
                target,
                result,
                condition,
                params,
            } => {
                if self.condition(condition, true)? {
                    self.call(target, result, params)?;
                }
            }
            Command::Exit(condition) => {
                if self.condition(condition, true)? {
                    self.return_from_script()?;
                }
            }
            Command::Terminate => self.scene.finished = true,
            Command::Wait {
                condition,
                time,
                stop_event,
            } => {
                return self.wait(condition, time, stop_event);
            }
            Command::Box(props) => {
                self.make_object(ObjectKind::Box, props)?;
            }
            Command::Image(props) => {
                self.make_object(ObjectKind::Image, props)?;
            }
            Command::MessageBox(props) => {
                self.make_object(ObjectKind::Message, props)?;
            }
            Command::Caption(props) => {
                self.make_object(ObjectKind::Caption, props)?;
            }
            Command::CgCaption(props) => {
                self.make_object(ObjectKind::CgCaption, props)?;
            }
            Command::Memo(props) => {
                self.make_object(ObjectKind::Memo, props)?;
            }
            Command::Slider(props) => {
                self.make_object(ObjectKind::Slider, props)?;
            }
            Command::Gauge(props) => {
                self.make_object(ObjectKind::Gauge, props)?;
            }
            Command::Button(props) => {
                self.make_object(ObjectKind::Button, props)?;
            }
            Command::Edit(props) => {
                self.make_object(ObjectKind::Edit, props)?;
            }
            Command::Tile(props) => {
                self.make_object(ObjectKind::Tile, props)?;
            }
            Command::Timer(props) => {
                let name = self.make_object(ObjectKind::Timer, props)?;
                let timer = &self.objects[&name];
                let deadline = self.clock_ms + timer_delay(timer);
                self.timers.insert(name, deadline);
            }
            Command::PropertyMotion {
                name,
                target,
                property,
                value,
                time,
                move_type,
                paused,
            } => {
                let name = self.eval_string(name)?;
                let target = self.eval_string(target)?;
                let property = property_index(&self.eval(property)?)?;
                let value = self.eval(value)?;
                let duration = self.eval(time)?.integer()?.max(0) as u64;
                let move_type = self.eval(move_type)?.integer()?;
                let paused = self.condition(paused, false)?;
                if let Some(target_obj) = self.objects.get(&target) {
                    let start_value = motion_start_value(target_obj, property);
                    self.insert_object(
                        name.clone(),
                        ObjectKind::Motion,
                        BTreeMap::from([(PAUSED, Value::Flag(paused))]),
                    )?;
                    self.motions.insert(
                        name,
                        Motion {
                            target,
                            property,
                            start_value,
                            value,
                            start_ms: self.clock_ms,
                            deadline: self.clock_ms + duration,
                            move_type,
                        },
                    );
                }
            }
            Command::Cinema(props) => {
                self.make_object(ObjectKind::Cinema, props)?;
            }
            Command::Movie(props) => {
                self.make_object(ObjectKind::Movie, props)?;
            }
            Command::Particle(props) => {
                self.make_object(ObjectKind::Particle, props)?;
            }
            Command::Fire(props) => {
                self.make_object(ObjectKind::Fire, props)?;
            }
            Command::MapImg(props) => {
                self.make_object(ObjectKind::MapImg, props)?;
            }
            Command::Wave(props) => {
                self.make_object(ObjectKind::Wave, props)?;
            }
            Command::Sound(props) => {
                self.make_object(ObjectKind::Sound, props)?;
            }
            Command::Scrollbar(props) => {
                self.make_object(ObjectKind::Scrollbar, props)?;
            }
            Command::MediaPlay(target) => {
                let name = self.eval_string(target)?;
                self.play_media(&name);
            }
            Command::MovieStop {
                target,
                time,
                wait,
                stop_event,
            } => {
                let name = self.eval_string(target)?;
                let fade_ms = self.eval(time)?.integer()?.max(0) as u32;
                let wait = self.condition(wait, false)?;
                self.eval(stop_event)?;
                let was_movie = self
                    .objects
                    .get(&name)
                    .is_some_and(|object| object.kind == ObjectKind::Movie);
                let stopped = self.audio.stop(&name, fade_ms) || was_movie;
                self.remove_object(&name);
                if stopped && wait && fade_ms > 0 {
                    self.record_timed_frame(fade_ms, Vec::new())?;
                }
            }
            Command::Flip {
                wipe,
                time,
                reverse,
                act,
                targets,
                delete,
                params,
                source,
                stop_event,
                difference_only,
            } => {
                let effect = self.eval(wipe)?.integer()?;
                let duration_ms = self.eval(time)?.integer()?.max(0) as u32;
                let reverse = self.condition(reverse, false)?;
                let action = self.condition(act, false)?;
                let delete = self.condition(delete, false)?;
                let targets = self.object_names(targets)?;
                let param0 = self.eval(&params[0])?.integer()?;
                let param1 = self.eval(&params[1])?.integer()?;
                let mask_source = self.eval_string(source)?;
                let mask_source = (!mask_source.is_empty()).then_some(mask_source);
                self.eval(stop_event)?;
                let difference_only = self.condition(difference_only, false)?;
                // Snapshot the rendered scene before Flip rebuilds the layers so the
                // transition can crossfade or wipe from it.
                self.update_background();
                let old_background = self.scene.background.clone();
                let old_layers = self.scene.image_layers.clone();
                self.flip(action, delete, &targets);
                self.update_background();
                if crossfade_requested(effect, duration_ms) {
                    let spec = FlipSpec {
                        wipe: effect,
                        reverse,
                        params: [param0, param1],
                        mask_source,
                        difference_only,
                    };
                    self.record_transition(&old_background, &old_layers, duration_ms, &spec)?;
                }
            }
            Command::Calc(expression) => {
                self.eval(expression)?;
            }
            Command::Declare {
                name,
                kind,
                initial,
                scope,
            } => {
                if *scope > 3 {
                    return Err(fail(format!("unsupported variable scope {scope}")));
                }
                let value = self.eval(initial)?;
                self.variables
                    .declare_scoped(name.clone(), *kind, value, *scope)?;
            }
            Command::RemoveVariable(name) => self.variables.remove(name),
            Command::GetProperty {
                name,
                property,
                result,
            } => {
                let name = self.eval_string(name)?;
                let property = property_index(&self.eval(property)?)?;
                let value = object_value(
                    &self.objects,
                    &self.audio,
                    &self.image_sizes,
                    &name,
                    property,
                    &self.scene.text,
                );
                self.variables.assign(result.clone(), value)?;
            }
            Command::SetProperty {
                name,
                property,
                value,
            } => {
                let name = self.eval_string(name)?;
                let property = property_index(&self.eval(property)?)?;
                let value = self.eval(value)?;
                if property == 1 {
                    let new_name = value.string()?;
                    if !new_name.is_empty() && new_name != name {
                        self.rename_object(&name, new_name);
                    }
                } else if let Some(object) = self.objects.get_mut(&name) {
                    if object.kind == ObjectKind::Sound {
                        match property {
                            VOLUME => self
                                .audio
                                .set_volume(&name, volume_percent(value.integer()?)),
                            REPEAT => self.audio.set_repeat(&name, value.truth()?),
                            _ => {}
                        }
                    }
                    object.set_property(property, value.clone());
                }
            }
            Command::DeleteObject(expression) => {
                let name = self.eval_string(expression)?;
                self.remove_object(&name);
            }
            Command::Text {
                text,
                target,
                history,
                wait,
                stop_event,
            } => {
                let target = self.eval_string(target)?;
                self.eval(history)?;
                let wait_at_end =
                    self.condition(wait, false)? && self.condition(stop_event, false)?;
                let pos = (self.frame.path.clone(), instruction.line);
                self.scene.is_read = self.read_positions.contains(&pos);
                if self.read_positions.len() < READ_POSITION_LIMIT {
                    self.read_positions.insert(pos);
                }
                if let Some(object) = self.objects.get_mut(&target) {
                    object.properties.insert(0x8b, Value::Flag(true));
                }
                let run = TextRun {
                    command: self.frame.pc - 1,
                    next: 0,
                    clear_before: false,
                    wait_at_end,
                    target,
                    wrote: false,
                };
                if !instruction.not_update {
                    self.update_background();
                }
                return self.write(run, text);
            }
            Command::ClearText(target) => {
                let target = self.eval_string(target)?;
                self.clear_text(&target);
            }
            Command::Menu(properties) => {
                self.open_menu(properties, false)?;
            }
            Command::PreviewMenu(properties) => {
                self.open_menu(properties, true)?;
            }
            Command::CloseMenu(target) => {
                let name = self.eval_string(target)?;
                self.remove_object(&name);
            }
            Command::While(condition) => {
                if !self.condition(condition, true)? {
                    self.move_loop(instruction.indent, false, false)?;
                }
            }
            Command::WhileLoop(step) => {
                self.eval(step)?;
                self.move_loop(instruction.indent, true, false)?;
                // LiveMaker pumps input while scripts poll for an event. The
                // click can change the condition before the next iteration.
                if step.0.is_empty() && self.present_input() {
                    return Ok(true);
                }
            }
            Command::Break(condition) => {
                if self.condition(condition, true)? {
                    self.move_loop(instruction.indent, false, true)?;
                }
            }
            Command::Continue(condition) => {
                if self.condition(condition, true)? {
                    self.move_loop(instruction.indent, true, true)?;
                }
            }
            Command::ClearHistory => {
                self.history.clear();
                self.pending_history_speaker = None;
                self.pending_history_text.clear();
                self.pending_history_spans.clear();
                self.history_count = 0;
                self.variables.assign("@HistoryCount".into(), Value::Int(0))?;
            }
            Command::FormatHistory(name, target) => {
                let name = self.eval_string(name)?;
                let target = self.eval_string(target)?;
                if !name.is_empty() {
                    self.history_formats.insert(name, target);
                }
            }
            Command::CallHist {
                target,
                index,
                count,
                cut_break,
                format_name,
            } => {
                let target_name = self.eval_string(target)?;
                let index = self.eval(index)?.integer()?;
                let count = self.eval(count)?.integer()?;
                let cut_break = self.condition(cut_break, false)?;
                let format_name = self.eval_string(format_name)?;
                self.call_history(target_name, index, count, cut_break, format_name)?;
            }
            Command::ClrRead => {
                self.read_positions.clear();
                self.scene.is_read = false;
            }
            Command::Cabinet(props, invert, targets) => {
                let props = self.eval_properties(props)?;
                let name = property_string(&props, 1)?;
                let invert = self.condition(invert, false)?;
                let targets = self.object_names(targets)?;
                self.cabinet(instruction.opcode == 60, name, invert, &targets)?;
            }
            Command::GameSave {
                slot,
                page,
                label,
                caption,
            } => {
                let slot = self.eval(slot)?;
                let caption = self.eval_string(caption)?;
                let has_resume = !page.is_empty() || *label != 0;
                match save_slot_number(&slot) {
                    Some(slot) => {
                        if has_resume {
                            let target = ResumeTarget {
                                page: page.clone(),
                                label: *label,
                            };
                            if let Ok(snap) = self.snapshot_with_resume(Some(target)) {
                                self.pending_save_snapshots.insert(slot, snap);
                            }
                        }
                        self.pending_saves.push(SaveRequest {
                            slot,
                            caption,
                            page: (!page.is_empty()).then(|| page.clone()),
                            label: has_resume.then_some(*label),
                        });
                    }
                    None => self.warn(format!(
                        "GameSave (0x26) slot {slot:?} is not a valid save slot; request skipped"
                    )),
                }
            }
            Command::GameLoad(slot) => {
                let slot = self.eval(slot)?;
                match save_slot_number(&slot) {
                    Some(slot) => self.pending_loads.push(LoadRequest { slot }),
                    None => self.warn(format!(
                        "GameLoad (0x27) slot {slot:?} is not a valid save slot; request skipped"
                    )),
                }
            }
            Command::Ignored(reason) => self.warn(*reason),
            Command::Directive => {}
            Command::Reset {
                target,
                all_clear,
                full,
            } => self.reset(target, *all_clear, *full)?,
        }
        if !instruction.not_update {
            self.update_background();
        }
        Ok(false)
    }

    fn branch(&mut self, indent: u32, condition: Option<&Expression>) -> Result<(), ScriptError> {
        let Some((current, taken)) = self.frame.branches.pop() else {
            return Err(fail("orphan Else/Elseif"));
        };
        if current != indent {
            return Err(fail("orphan Else/Elseif"));
        }
        // A previously selected block suppresses all the remaining arms. Keep
        // that history separate from whether this particular block will run.
        if taken {
            self.skip_block(indent)?;
            self.frame.branches.push((indent, true));
        } else {
            let matches = match condition {
                Some(expr) => self.condition(expr, false)?,
                None => true,
            };
            self.frame.branches.push((indent, matches));
            if !matches {
                self.skip_block(indent)?;
            }
        }
        Ok(())
    }

    fn skip_block(&mut self, indent: u32) -> Result<(), ScriptError> {
        let path = self.frame.path.clone();
        let program = self.program(&path)?;
        while program
            .instructions
            .get(self.frame.pc)
            .is_some_and(|item| item.indent > indent)
        {
            self.frame.pc += 1;
        }
        Ok(())
    }

    fn move_loop(&mut self, indent: u32, repeat: bool, from_body: bool) -> Result<(), ScriptError> {
        let program = self.program(&self.frame.path.clone())?;
        let current = self.frame.pc - 1;
        let locate_end = |start: usize, level: u32| {
            program.instructions[start + 1..]
                .iter()
                .position(|item| {
                    item.indent == level && matches!(item.command, Command::WhileLoop(_))
                })
                .map(|offset| start + 1 + offset)
        };
        let (start, end) = if from_body || repeat {
            program.instructions[..current]
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, item)| matches!(item.command, Command::While(_)))
                .filter(|(_, item)| {
                    if from_body {
                        item.indent < indent
                    } else {
                        item.indent == indent
                    }
                })
                .find_map(|(index, item)| {
                    let end = locate_end(index, item.indent)?;
                    (end >= current).then_some((index, end))
                })
        } else {
            locate_end(current, indent).map(|end| (current, end))
        }
        .ok_or_else(|| fail("unmatched loop instruction"))?;
        self.frame.pc = match (repeat, from_body) {
            (true, true) => end,
            (true, false) => start,
            _ => end + 1,
        };
        Ok(())
    }

    fn invoke(&mut self, spec: &str, sender: &str, args: Vec<Value>) -> Result<(), ScriptError> {
        self.invoke_with_origin(None, spec, sender, args)
    }

    fn invoke_event(
        &mut self,
        origin: EventOrigin,
        spec: &str,
        sender: &str,
        args: Vec<Value>,
    ) -> Result<(), ScriptError> {
        self.invoke_with_origin(Some(origin), spec, sender, args)
    }

    fn invoke_with_origin(
        &mut self,
        origin: Option<EventOrigin>,
        spec: &str,
        sender: &str,
        args: Vec<Value>,
    ) -> Result<(), ScriptError> {
        let (script, label) = spec.rsplit_once(':').unwrap_or((spec, ""));
        let path = script_key(script)?;
        let line = if label.is_empty() {
            0
        } else {
            self.program(&path)?
                .instructions
                .iter()
                .enumerate()
                .find_map(|(index, item)| match &item.command {
                    Command::Label(name) if name == label => Some(index as u32),
                    _ => None,
                })
                .or_else(|| label.parse().ok())
                .ok_or_else(|| fail(format!("{path}: missing callback label {label:?}")))?
        };
        if self.idle_event_loop {
            self.idle_event_loop = false;
            let (dest_path, pc) = self.destination(&Target { path, line })?;
            self.frame = Frame {
                path: dest_path,
                pc,
                result: String::new(),
                args: Arc::new(args),
                branches: Vec::new(),
                writing: None,
                pending_callback: None,
                wait_deadline: None,
                event_origin: origin,
            };
            self.variables.clear_frames();
            self.set_arguments()?;
        } else {
            if let Some(ref origin) = origin {
                if let Some(target_depth) = self.stale_event_depth(origin) {
                    self.unwind_to_depth(target_depth)?;
                }
            }
            self.enter_call_with_origin(&Target { path, line }, "", args, origin)?;
        }
        self.variables
            .assign("@Sender".into(), Value::Str(sender.to_owned()))
    }

    /// Detects an earlier interactive callback for the same UI event that never
    /// returned (e.g. a save-name validation handler that jumps back to the wait
    /// loop or re-opens the same input dialog on empty input). Unwinding back to
    /// its caller prevents repeated submissions from exhausting `CALL_LIMIT` or
    /// re-running post-wait code multiple times once the dialog finally closes.
    fn stale_event_depth(&self, origin: &EventOrigin) -> Option<usize> {
        for depth in (1..=self.calls.len()).rev() {
            let frame = if depth == self.calls.len() {
                &self.frame
            } else {
                &self.calls[depth].0
            };
            let matches = match (&frame.event_origin, origin) {
                (
                    Some(EventOrigin::TextInput { root: existing }),
                    EventOrigin::TextInput { root },
                ) => existing == root,
                (
                    Some(EventOrigin::Slider { name: existing }),
                    EventOrigin::Slider { name },
                ) => existing == name,
                (
                    Some(EventOrigin::Link {
                        target: t1,
                        event: e1,
                    }),
                    EventOrigin::Link {
                        target: t2,
                        event: e2,
                    },
                ) => t1 == t2 && e1 == e2,
                (
                    Some(EventOrigin::Choice {
                        name: n1,
                        callback: c1,
                    }),
                    EventOrigin::Choice {
                        name: n2,
                        callback: c2,
                    },
                ) => {
                    n1 == n2
                        && c1 == c2
                        && self.calls[depth - 1].0.path == self.frame.path
                        && self.calls[depth - 1].0.pc == self.frame.pc
                }
                _ => false,
            };
            if matches {
                return Some(depth);
            }
        }
        None
    }

    fn unwind_to_depth(&mut self, target_depth: usize) -> Result<(), ScriptError> {
        while self.calls.len() >= target_depth {
            let Some((caller, previous_result, previous_sender)) = self.calls.pop() else {
                break;
            };
            self.variables.leave_frame();
            self.variables
                .assign("@Result".to_owned(), previous_result)?;
            self.variables
                .assign("@Sender".to_owned(), previous_sender)?;
            self.frame = caller;
        }
        self.set_arguments()
    }

    fn destination(&mut self, target: &Target) -> Result<(String, usize), ScriptError> {
        let path = if target.path.is_empty() {
            self.frame.path.clone()
        } else {
            script_key(&target.path)?
        };
        let program = self.program(&path)?;
        let index = if target.line == 0 {
            0
        } else if program
            .instructions
            .get(target.line as usize)
            .is_some_and(|item| matches!(item.command, Command::Label(_)))
        {
            target.line as usize
        } else {
            *program
                .labels
                .get(&target.line)
                .ok_or_else(|| fail(format!("{path}: missing label at line {}", target.line)))?
        };
        Ok((path, index))
    }

    fn call(
        &mut self,
        target: &Target,
        result: &str,
        args: &[Expression],
    ) -> Result<(), ScriptError> {
        let args = args
            .iter()
            .map(|arg| self.eval(arg))
            .collect::<Result<Vec<_>, _>>()?;
        self.enter_call(target, result, args)
    }

    fn enter_call(
        &mut self,
        target: &Target,
        result: &str,
        args: Vec<Value>,
    ) -> Result<(), ScriptError> {
        self.enter_call_with_origin(target, result, args, None)
    }

    fn enter_call_with_origin(
        &mut self,
        target: &Target,
        result: &str,
        args: Vec<Value>,
        event_origin: Option<EventOrigin>,
    ) -> Result<(), ScriptError> {
        if self.calls.len() >= CALL_LIMIT {
            return Err(fail("script call stack limit exceeded"));
        }
        let (path, pc) = self.destination(target)?;
        let caller = std::mem::replace(
            &mut self.frame,
            Frame {
                path,
                pc,
                result: result.to_owned(),
                args: Arc::new(args),
                branches: Vec::new(),
                writing: None,
                pending_callback: None,
                wait_deadline: None,
                event_origin,
            },
        );
        let saved_result = self.variables.read("@Result").unwrap_or_default();
        let saved_sender = self.variables.read("@Sender").unwrap_or_default();
        self.calls.push((caller, saved_result, saved_sender));
        self.variables.enter_frame();
        self.set_arguments()
    }

    fn set_arguments(&mut self) -> Result<(), ScriptError> {
        self.variables.assign(
            "@ParamCount".to_owned(),
            Value::Int(self.frame.args.len() as i32),
        )?;
        self.variables.assign(
            "@ParamStr".to_owned(),
            Value::Array(Arc::clone(&self.frame.args)),
        )?;
        self.variables.assign(
            "@StackCount".to_owned(),
            Value::Int(self.calls.len() as i32),
        )?;
        Ok(())
    }

    fn return_from_script(&mut self) -> Result<(), ScriptError> {
        if let Some((caller, previous_result, previous_sender)) = self.calls.pop() {
            let result = self.variables.read("@Result").unwrap_or_default();
            self.variables.leave_frame();
            self.variables
                .assign("@Result".to_owned(), previous_result)?;
            self.variables
                .assign("@Sender".to_owned(), previous_sender)?;
            let callee = std::mem::replace(&mut self.frame, caller);
            if !callee.result.is_empty() {
                self.variables.assign(callee.result, result)?;
            }
            self.set_arguments()?;
        } else if self.present_input() || self.present_clickables() {
            self.idle_event_loop = true;
        } else {
            self.scene.finished = true;
        }
        Ok(())
    }

    fn open_menu(&mut self, expressions: &Properties, is_preview: bool) -> Result<(), ScriptError> {
        let properties = self.eval_properties(expressions)?;
        let name = property_string(&properties, 1)?;
        if name.is_empty() {
            return Err(fail("menu object has an empty name"));
        }
        let preview = if is_preview {
            let path = key(&property_string(&properties, 3)?).map_err(fail)?;
            Some(
                self.previews
                    .get(&path)
                    .cloned()
                    .ok_or_else(|| fail(format!("missing preview menu {path:?}")))?
                    .map_err(fail)?,
            )
        } else {
            None
        };
        let choices: Vec<_> = if let Some(buttons) = &preview {
            buttons.iter().map(|button| button.name.clone()).collect()
        } else {
            property_string(&properties, 0x33)?
                .lines()
                .filter(|line| !line.is_empty())
                .take(CHOICE_LIMIT + 1)
                .map(str::to_owned)
                .collect()
        };
        // A menu may legitimately be empty (for example a Windows MIDI device list
        // on Android); it still exists as an object and can be queried/closed later.
        if choices.len() > CHOICE_LIMIT {
            return Err(fail("invalid menu choices"));
        }
        let on_select = property_string(&properties, 0x49)?;
        let (callback, click) = if is_preview {
            (property_string(&properties, 0x2c)?, on_select)
        } else {
            (on_select, String::new())
        };
        if callback.is_empty() && !is_preview {
            return Err(fail("menu has no OnSelect callback"));
        }
        let auto_scrap = properties
            .get(&0x48)
            .map(Value::truth)
            .transpose()?
            .unwrap_or(false);
        let count = choices.len();
        let mut properties = properties;
        properties.insert(0x2e, Value::Int(count as i32));
        self.insert_object(name.clone(), ObjectKind::Menu, properties)?;
        self.menus.insert(
            name,
            MenuInput {
                callback,
                auto_scrap,
                choices,
                preview,
                click,
                hidden: vec![false; count],
                disabled: vec![false; count],
                checked: vec![false; count],
                selected: vec![false; count],
            },
        );
        Ok(())
    }

    fn present_menu(&mut self) -> bool {
        // An older menu can stay visible beneath a newly opened modal menu.
        // A click-only toolbar is addressable by scripts but does not complete a choice.
        let Some((name, menu)) = self
            .menus
            .iter()
            .filter(|(name, menu)| {
                !menu.callback.is_empty() && visible_on_primary(&self.objects, name)
            })
            .max_by_key(|(name, _)| self.objects[*name].sequence)
        else {
            return false;
        };
        let (left, top) = object_position(&self.objects, name, 0);
        let object = &self.objects[name];
        self.scene.choices.clear();
        self.scene.choice_images.clear();
        self.scene.choice_menu = menu.preview.is_none().then(|| ChoiceMenu {
            x: (object.optional_number(4).is_some() || left != 0).then_some(left),
            y: (object.optional_number(5).is_some() || top != 0).then_some(top),
            width: object.optional_number(6).filter(|width| *width > 0),
            height: object.optional_number(7).filter(|height| *height > 0),
            style: StageTextStyle::from_object(object),
            rows: Vec::new(),
        });
        for (index, choice) in menu.choices.iter().enumerate() {
            if menu.hidden[index] {
                continue;
            }
            let scene_index = self.scene.choices.len();
            if let Some(layout) = &mut self.scene.choice_menu {
                layout.rows.push(ChoiceMenuRow {
                    row: layout.rows.len(),
                    index: (!menu.disabled[index]).then_some(scene_index),
                    text: choice.clone(),
                    checked: menu.checked[index],
                });
            }
            if menu.disabled[index] {
                continue;
            }
            self.scene.choices.push(choice.clone());
            if let Some(button) = menu.preview.as_ref().and_then(|buttons| buttons.get(index)) {
                if let Some(source) = &button.image {
                    self.scene.choice_images.push(ChoiceImage {
                        index: scene_index,
                        source: source.clone(),
                        left: left.saturating_add(button.x),
                        top: top.saturating_add(button.y),
                    });
                }
            }
        }
        let shown = !self.scene.choices.is_empty();
        if !shown {
            self.scene.choice_menu = None;
        }
        self.presented_menu = shown.then(|| name.clone());
        shown
    }

    fn present_input(&mut self) -> bool {
        self.present_text_input() || self.present_menu()
    }

    /// Surface visible clickable components as host choices.
    ///
    /// Scripts that poll a variable written by an OnClick callback (the dice
    /// minigame is one) can only progress when the host can press one of the
    /// on-stage buttons. Turning them into choices keeps the runtime headless:
    /// the host picks an entry instead of reporting canvas coordinates.
    fn present_clickables(&mut self) -> bool {
        if self.presented_menu.is_some() || self.presented_text_input.is_some() {
            return false;
        }
        let mut candidates: Vec<(usize, String, String)> = self
            .objects
            .iter()
            .filter_map(|(name, object)| {
                if !is_clickable_kind(object.kind)
                    || !visible_on_primary(&self.objects, name)
                    || object.number(IGNORE_MOUSE, 0) != 0
                {
                    return None;
                }
                let callback = clickable_callback(object)?;
                Some((object.sequence, name.clone(), callback))
            })
            .collect();
        if candidates.is_empty() {
            // Fall back to visible mouse-interactive hover nodes (e.g. scenario map
            // pins that open a confirmation popup on OnMouseIn) when no direct click
            // buttons are active on stage.
            candidates = self
                .objects
                .iter()
                .filter_map(|(name, object)| {
                    if !is_clickable_kind(object.kind)
                        || !visible_on_primary(&self.objects, name)
                        || object.number(IGNORE_MOUSE, 0) != 0
                    {
                        return None;
                    }
                    let callback = property_string(&object.properties, ON_MOUSE_IN)
                        .ok()
                        .filter(|cb| !cb.is_empty())?;
                    Some((object.sequence, name.clone(), callback))
                })
                .collect();
        }
        if candidates.is_empty() {
            return false;
        }
        candidates.sort_unstable_by_key(|(seq, _, _)| *seq);
        let mut choices = Vec::with_capacity(candidates.len());
        let mut choice_images = Vec::new();
        let mut buttons = Vec::with_capacity(candidates.len());
        for (_, name, callback) in candidates {
            let object = &self.objects[&name];
            let label = property_string(&object.properties, TEXT)
                .ok()
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| name.clone());
            let choice_index = choices.len();
            if object.kind == ObjectKind::Image {
                if let Ok(source) = property_string(&object.properties, 3) {
                    if !source.is_empty() {
                        let (left, top) = object_position(&self.objects, &name, 0);
                        choice_images.push(ChoiceImage {
                            index: choice_index,
                            source: source.to_owned(),
                            left,
                            top,
                        });
                    }
                }
            }
            choices.push(label.clone());
            buttons.push(PresentedButton {
                name,
                label,
                callback,
            });
        }
        self.scene.choices = choices;
        self.scene.choice_images = choice_images;
        self.scene.choice_menu = None;
        self.presented_buttons = Some(buttons);
        true
    }

    fn present_text_input(&mut self) -> bool {
        let Ok(Value::Str(focus)) = self.variables.read("@ActiveCompo") else {
            return false;
        };
        let Some(edit) = self.objects.get(&focus) else {
            return false;
        };
        // @ActiveCompo may point at an Edit for a form, or at a Button for a
        // button-only dialog (confirmation / option dialogs). Both use the same
        // host input overlay; a button dialog has zero text fields.
        let button_dialog = edit.kind == ObjectKind::Button;
        if !matches!(edit.kind, ObjectKind::Edit | ObjectKind::Button)
            || !visible_on_primary(&self.objects, &focus)
        {
            return false;
        }
        let Some(root) = component_root(&self.objects, &focus) else {
            return false;
        };
        let mut components: Vec<_> = self
            .objects
            .iter()
            .filter(|(name, object)| {
                matches!(
                    object.kind,
                    ObjectKind::Caption | ObjectKind::Button | ObjectKind::Edit
                ) && component_root(&self.objects, name) == Some(root)
                    && visible_on_primary(&self.objects, name)
            })
            .collect();
        components.sort_unstable_by_key(|(_, object)| object.sequence);
        let mut fields = Vec::new();
        let mut scene_fields = Vec::new();
        let mut buttons = Vec::new();
        let mut prompt = None;
        for (name, component) in components {
            let label = property_string(&component.properties, TEXT).unwrap_or_default();
            match component.kind {
                ObjectKind::Edit if component.number(READ_ONLY, 0) == 0 => {
                    fields.push(name.clone());
                    scene_fields.push(TextField {
                        text: label,
                        ime_mode: component.number(IME_MODE, 0),
                    });
                }
                ObjectKind::Button => {
                    let callback =
                        property_string(&component.properties, TIMER_CALLBACK).unwrap_or_default();
                    if !callback.is_empty() {
                        buttons.push((
                            component.number(HANDLE_KEY, 0) != 0,
                            label,
                            (name.clone(), callback),
                        ));
                    }
                }
                ObjectKind::Caption if !label.is_empty() && prompt.is_none() => {
                    prompt = Some(label);
                }
                _ => {}
            }
        }
        if fields.is_empty() && !button_dialog {
            return false;
        }
        let Some(submit_index) = buttons
            .iter()
            .position(|(default, _, _)| *default)
            .or_else(|| (!buttons.is_empty()).then_some(0))
        else {
            return false;
        };
        let (_, submit_label, submit) = buttons.remove(submit_index);
        let cancel = buttons.into_iter().next();
        self.scene.text_input = Some(TextInput {
            prompt: prompt.unwrap_or_default(),
            fields: scene_fields,
            submit_label,
            cancel_label: cancel.as_ref().map(|(_, label, _)| label.clone()),
        });
        self.presented_text_input = Some(PresentedTextInput {
            root: root.to_owned(),
            fields,
            submit,
            cancel: cancel.map(|(_, _, button)| button),
        });
        true
    }

    fn choose(&mut self, index: usize) -> Result<(), ScriptError> {
        if let Some(buttons) = self.presented_buttons.take() {
            let button = buttons
                .get(index)
                .ok_or_else(|| fail("choice is no longer available"))?;
            let (name, label, callback) =
                (button.name.clone(), button.label.clone(), button.callback.clone());
            self.scene.choices.clear();
            self.scene.choice_images.clear();
            self.scene.choice_menu = None;
            self.variables
                .assign("@SelStr".to_owned(), Value::Str(label))?;
            self.variables
                .assign("@SelIndex".to_owned(), Value::Int(index as i32))?;
            return self.invoke_event(
                EventOrigin::Choice {
                    name: name.clone(),
                    callback: callback.clone(),
                },
                &callback,
                &name,
                Vec::new(),
            );
        }
        let name = self
            .presented_menu
            .take()
            .ok_or_else(|| fail("no active menu"))?;
        let menu = self
            .menus
            .get(&name)
            .ok_or_else(|| fail("no active menu"))?;
        let original_index = (0..menu.choices.len())
            .filter(|index| !menu.hidden[*index] && !menu.disabled[*index])
            .nth(index)
            .ok_or_else(|| fail("choice is no longer available"))?;
        let choice = Value::Str(menu.choices[original_index].clone());
        let selected_index = Value::Int(original_index as i32);
        self.variables
            .assign("@SelStr".to_owned(), choice.clone())?;
        self.variables
            .assign("@SelIndex".to_owned(), selected_index.clone())?;
        self.scene.choices.clear();
        self.scene.choice_images.clear();
        self.scene.choice_menu = None;
        let callback = menu.callback.clone();
        let click = menu.click.clone();
        let args = vec![choice, selected_index];
        if menu.auto_scrap {
            self.remove_object(&name);
        }
        if click.is_empty() {
            self.invoke_event(
                EventOrigin::Choice {
                    name: name.clone(),
                    callback: callback.clone(),
                },
                &callback,
                &name,
                args,
            )
        } else {
            self.frame.pending_callback = Some((callback, name.clone(), args.clone()));
            self.invoke(&click, &name, args)
        }
    }

    fn rename_object(&mut self, old_name: &str, new_name: String) {
        rename_object_maps(
            &mut self.objects,
            &mut self.menus,
            &mut self.timers,
            &mut self.motions,
            &mut self.audio,
            &mut self.presented_menu,
            old_name,
            new_name,
        );
    }

    fn remove_object(&mut self, name: &str) {
        remove_object_maps(
            &mut self.objects,
            &mut self.menus,
            &mut self.timers,
            &mut self.motions,
            &mut self.audio,
            name,
        );
    }

    fn object_names(&mut self, args: &[Expression]) -> Result<HashSet<String>, ScriptError> {
        let mut names = HashSet::new();
        for arg in args {
            names.extend(self.eval_string(arg)?.lines().map(str::to_owned));
        }
        Ok(names)
    }

    fn flip(&mut self, stay: bool, delete: bool, targets: &HashSet<String>) {
        let mut hidden = Vec::new();
        for (name, object) in &mut self.objects {
            if matches!(
                object.kind,
                ObjectKind::Timer | ObjectKind::Motion | ObjectKind::Sound | ObjectKind::Cabinet
            ) {
                continue;
            }
            match object.parent() {
                "\x01" => {
                    object.properties.remove(&2);
                }
                "" if targets.contains(name) != stay => {
                    if delete {
                        hidden.push(name.clone());
                    } else {
                        object.properties.insert(2, Value::Str("\x01".into()));
                    }
                }
                _ => {}
            }
        }
        hidden.sort_unstable();
        for name in hidden {
            self.remove_object(&name);
        }
    }

    fn cabinet(
        &mut self,
        load: bool,
        name: String,
        invert: bool,
        targets: &HashSet<String>,
    ) -> Result<(), ScriptError> {
        let source = if load { name.as_str() } else { "\x01" };
        let destination = if load { "\x01" } else { &name };
        for (object_name, object) in &mut self.objects {
            if object.parent() == source && targets.contains(object_name) != invert {
                object
                    .properties
                    .insert(2, Value::Str(destination.to_owned()));
            }
        }
        if !load && !self.objects.contains_key(&name) {
            self.insert_object(name, ObjectKind::Cabinet, BTreeMap::new())?;
        }
        Ok(())
    }

    fn eval_properties(
        &mut self,
        props: &Properties,
    ) -> Result<BTreeMap<usize, Value>, ScriptError> {
        props
            .iter()
            .map(|(key, expression)| Ok((*key, self.eval(expression)?)))
            .collect()
    }

    fn make_object(
        &mut self,
        kind: ObjectKind,
        properties: &Properties,
    ) -> Result<String, ScriptError> {
        let mut name = properties
            .get(&1)
            .map(|name| self.eval_string(name))
            .transpose()?
            .unwrap_or_default();
        // LiveMaker allows anonymous visual components (for example option labels
        // compiled as Caption without Name). Give them a deterministic internal name
        // so the scene can still be built and replayed; scripts cannot reference it.
        if name.is_empty() {
            name = format!("\x02anonymous{}", self.sequence + 1);
        }
        let mut initial = BTreeMap::new();
        if let Some(source) = properties.get(&3) {
            let source = self.eval(source)?;
            if let Value::Str(path) = &source {
                if let Some(&(width, height)) =
                    key(path).ok().and_then(|path| self.image_sizes.get(&path))
                {
                    initial.insert(6, Value::Int(width));
                    initial.insert(7, Value::Int(height));
                }
            }
            initial.insert(3, source);
        }
        self.insert_object(name.clone(), kind, initial)?;
        for (&index, expression) in properties {
            if index == 1 || index == 3 {
                continue;
            }
            let value = self.eval(expression)?;
            if value != Value::Empty {
                self.objects
                    .get_mut(&name)
                    .unwrap()
                    .set_property(index, value);
            }
        }
        if kind == ObjectKind::Caption
            && !name.starts_with('\x02')
            && self.objects[&name].parent().is_empty()
        {
            self.scene.title = self.objects[&name]
                .properties
                .get(&0x33)
                .map(Value::string)
                .transpose()?
                .filter(|title| !title.is_empty());
        }
        if kind == ObjectKind::Sound && self.objects[&name].number(PAUSED, 0) == 0 {
            self.play_sound(&name);
        }
        if kind == ObjectKind::Movie && self.objects[&name].number(PAUSED, 0) == 0 {
            self.objects
                .get_mut(&name)
                .unwrap()
                .properties
                .insert(PLAYING, Value::Flag(true));
        }
        Ok(name)
    }

    fn play_media(&mut self, name: &str) {
        let Some(kind) = self.objects.get(name).map(|object| object.kind) else {
            return;
        };
        match kind {
            ObjectKind::Sound => self.play_sound(name),
            ObjectKind::Movie => {
                if let Some(object) = self.objects.get_mut(name) {
                    object.properties.insert(PAUSED, Value::Flag(false));
                    object.properties.insert(PLAYING, Value::Flag(true));
                }
            }
            _ => {}
        }
    }

    fn complete_non_looping_movies(&mut self) {
        let finishing: Vec<(String, bool, Option<String>)> = self
            .objects
            .iter()
            .filter_map(|(name, object)| {
                if object.kind != ObjectKind::Movie
                    || object.number(PLAYING, 0) == 0
                    || object.number(PAUSED, 0) != 0
                    || object.number(REPEAT, 0) != 0
                {
                    return None;
                }
                let auto_scrap = object.number(AUTOSCRAP, 0) != 0;
                let callback = property_string(&object.properties, PR_ONPLAYEND)
                    .ok()
                    .filter(|cb| !cb.is_empty());
                Some((name.clone(), auto_scrap, callback))
            })
            .collect();
        for (name, auto_scrap, callback) in finishing {
            if let Some(object) = self.objects.get_mut(&name) {
                object.properties.insert(PLAYING, Value::Flag(false));
            }
            if auto_scrap {
                self.remove_object(&name);
            }
            if let Some(cb) = callback {
                if self.frame.pending_callback.is_none() {
                    self.frame.pending_callback = Some((cb, name, Vec::new()));
                }
            }
        }
    }

    fn play_sound(&mut self, name: &str) {
        if let Some(object) = self
            .objects
            .get(name)
            .filter(|object| object.kind == ObjectKind::Sound)
        {
            if let Some(source) = object.source().filter(|path| key(path).is_ok()) {
                self.audio.play(
                    name,
                    source,
                    object.number(REPEAT, 0) != 0,
                    volume_percent(object.number(VOLUME, 1000)),
                );
            }
        }
    }

    fn insert_object(
        &mut self,
        name: String,
        kind: ObjectKind,
        properties: BTreeMap<usize, Value>,
    ) -> Result<(), ScriptError> {
        if !self.objects.contains_key(&name) && self.objects.len() >= OBJECT_LIMIT {
            return Err(fail("scene object limit exceeded"));
        }
        self.sequence += 1;
        self.audio.stop(&name, 0);
        self.menus.remove(&name);
        self.timers.remove(&name);
        self.motions.remove(&name);
        let message_text = if kind == ObjectKind::Message {
            self.scene.message_layers.get_or_insert_with(Vec::new);
            property_string(&properties, TEXT).unwrap_or_default()
        } else {
            String::new()
        };
        self.objects.insert(
            name,
            Object {
                kind,
                sequence: self.sequence,
                properties,
                message_text,
                message_spans: Vec::new(),
                indent_level: 0,
                div_align: None,
                div_pad_left: 0,
                div_pad_right: 0,
                div_no_height: false,
            },
        );
        Ok(())
    }

    fn update_background(&mut self) {
        let suppressed_root = self
            .presented_text_input
            .as_ref()
            .map(|input| input.root.as_str());
        let (background, image_layers) = compose_layers(
            &self.objects,
            &self.image_frames,
            suppressed_root,
            false,
            self.scene.canvas_width,
            self.scene.canvas_height,
        );
        self.scene.background = background;
        self.scene.image_layers = image_layers;
    }

    fn update_movies(&mut self) {
        let suppressed_root = self
            .presented_text_input
            .as_ref()
            .map(|input| input.root.as_str());
        let canvas_w = self.scene.canvas_width.max(1);
        let canvas_h = self.scene.canvas_height.max(1);
        let mut items: Vec<(i32, usize, MovieLayer)> = self
            .objects
            .iter()
            .filter_map(|(name, object)| {
                if object.kind != ObjectKind::Movie
                    || suppressed_root
                        .is_some_and(|root| component_root(&self.objects, name) == Some(root))
                    || !visible_on_primary(&self.objects, name)
                {
                    return None;
                }
                let playing = object.number(PLAYING, 0) != 0;
                let paused = object.number(PAUSED, 0) != 0;
                if !playing && paused {
                    return None;
                }
                let source = object.source().filter(|path| key(path).is_ok())?;
                let (left, top) = object_position(&self.objects, name, 0);
                let width = object.number(6, canvas_w);
                let height = object.number(7, canvas_h);
                let width = if width > 0 { width } else { canvas_w };
                let height = if height > 0 { height } else { canvas_h };
                let opacity = object.number(0x0c, 255).clamp(0, 255) as u8;
                Some((
                    object.number(0x0d, 0),
                    object.sequence,
                    MovieLayer {
                        name: name.clone(),
                        source: source.to_owned(),
                        left,
                        top,
                        width,
                        height,
                        volume: volume_percent(object.number(VOLUME, 1000)),
                        looping: object.number(REPEAT, 0) != 0,
                        paused,
                        opacity,
                    },
                ))
            })
            .collect();
        items.sort_unstable_by_key(|(priority, sequence, _)| (*priority, *sequence));
        self.scene.movies = items.into_iter().map(|(_, _, movie)| movie).collect();
    }

    fn update_messages(&mut self) {
        let messages = compose_messages(
            &self.objects,
            self.scene.canvas_width,
            self.scene.canvas_height,
            false,
        );
        self.scene.text_links = self
            .text_links
            .iter()
            .filter(|link| {
                messages
                    .iter()
                    .any(|layer| layer.visible && layer.name == link.target)
            })
            .cloned()
            .collect();
        if messages.is_empty() {
            if let Some(existing) = &mut self.scene.message_layers {
                existing.clear();
            }
            return;
        }
        self.scene.message_layers = Some(messages);
    }

    fn update_sliders(&mut self) {
        let suppressed_root = self
            .presented_text_input
            .as_ref()
            .map(|input| input.root.as_str());
        let mut items: Vec<(i32, usize, SliderControl)> = self
            .objects
            .iter()
            .filter_map(|(name, object)| {
                if !matches!(object.kind, ObjectKind::Slider | ObjectKind::Scrollbar)
                    || suppressed_root
                        .is_some_and(|root| component_root(&self.objects, name) == Some(root))
                    || !visible_on_primary(&self.objects, name)
                    || object.number(READ_ONLY, 0) != 0
                {
                    return None;
                }
                let vertical = object.number(ORIENTATION, 0) == 1;
                let bar_size = object.number(BAR_SIZE, 16).max(1);
                let default_width = if vertical { bar_size } else { 100 };
                let default_height = if vertical { 100 } else { bar_size };
                let width = object.number(6, default_width).max(0);
                let height = object.number(7, default_height).max(0);
                let min = object.number(MIN_VALUE, 0);
                let max = object.number(MAX_VALUE, 100);
                if width <= 0 || height <= 0 || max <= min {
                    return None;
                }
                let (left, top) = object_position(&self.objects, name, 0);
                let value = object.number(CURRENT_VALUE, min).clamp(min, max);
                Some((
                    object.number(0x0d, 0),
                    object.sequence,
                    SliderControl {
                        name: name.clone(),
                        left,
                        top,
                        width,
                        height,
                        vertical,
                        min,
                        max,
                        value,
                        bar_size,
                    },
                ))
            })
            .collect();
        items.sort_unstable_by_key(|(priority, sequence, _)| (*priority, *sequence));
        self.scene.sliders = items.into_iter().map(|(_, _, control)| control).collect();
    }

    fn wait(
        &mut self,
        condition: &Expression,
        time: &Expression,
        stop_event: &Expression,
    ) -> Result<bool, ScriptError> {
        let mut dependencies = WaitDependencies::default();
        if !condition.0.is_empty() && !self.eval_for_wait(condition, &mut dependencies)?.truth()? {
            self.frame.wait_deadline = None;
            return Ok(false);
        }
        let stop_event = self.condition(stop_event, false)?;
        let milliseconds = self.eval(time)?.integer()?;
        let wait_audio = dependencies.audio;
        if !stop_event && wait_audio.is_empty() && (milliseconds > 0 || dependencies.timed_objects)
        {
            let deadline = if milliseconds > 0 {
                Some(
                    *self
                        .frame
                        .wait_deadline
                        .get_or_insert(self.clock_ms + milliseconds as u64),
                )
            } else {
                None
            };
            if self.process_next_event(deadline, dependencies.timed_objects)? {
                return Ok(false);
            }
        }
        if milliseconds > 0 {
            let remaining = self
                .frame
                .wait_deadline
                .take()
                .map_or(milliseconds as u64, |deadline| {
                    deadline.saturating_sub(self.clock_ms)
                });
            if remaining > 0 {
                let merged = self.advance_clock_with_motions(remaining as u32)?;
                // A loop that keeps returning to the same Wait is polling for
                // input; yield so the host can deliver it. Polls whose frames
                // change (an animated dice/slot minigame) must also eventually
                // yield, otherwise the script can never receive the click it
                // waits for and the instruction budget aborts the scene.
                let key = (self.frame.path.clone(), self.frame.pc - 1);
                let count = match &self.idle_poll {
                    Some((path, pc, count)) if *path == key.0 && *pc == key.1 => *count + 1,
                    _ => 1,
                };
                if count >= IDLE_POLL_YIELD {
                    self.idle_poll = None;
                    if self.present_clickables() {
                        return Ok(true);
                    }
                    return Ok(merged);
                }
                self.idle_poll = Some((key.0, key.1, count));
            }
            return Ok(false);
        }
        if !wait_audio.is_empty() {
            // The frontend waits for completion. The subsequent script starts
            // from the state it will see when those clips have ended.
            self.record_timed_frame(0, wait_audio.values().copied().collect())?;
            for channel in wait_audio.keys() {
                self.audio.complete(channel);
                if self
                    .objects
                    .get(channel)
                    .is_some_and(|object| object.number(AUTOSCRAP, 0) != 0)
                {
                    self.remove_object(channel);
                }
            }
            return Ok(false);
        }
        if self.present_input()
            || (!condition.0.is_empty()
                && !is_literal_true(condition)
                && self.present_clickables())
        {
            // The handler can change the wait predicate before it is rechecked.
            self.frame.pc -= 1;
        } else {
            self.parked_at_wait = true;
        }
        Ok(true)
    }

    fn process_next_event(
        &mut self,
        until: Option<u64>,
        pump_idle: bool,
    ) -> Result<bool, ScriptError> {
        let active = |name: &str| self.objects[name].number(PAUSED, 0) == 0;
        let timer_active = |timer: &Object| {
            timer.number(PAUSED, 0) == 0
                && (pump_idle
                    || timer.number(TIMER_DELAY, 0) > 0
                    || timer.number(AUTOSCRAP, 0) != 0)
        };
        let next = self
            .timers
            .iter()
            .filter(|(name, _)| timer_active(&self.objects[*name]))
            .map(|(_, &deadline)| deadline)
            .chain(
                self.motions
                    .iter()
                    .filter(|(name, _)| active(name))
                    .map(|(_, motion)| motion.deadline),
            )
            .min();
        let Some(next) = next.filter(|&next| until.is_none_or(|until| next <= until)) else {
            return Ok(false);
        };
        if next > self.clock_ms {
            let delay = u32::try_from(next - self.clock_ms)
                .map_err(|_| fail("timer delay exceeds supported range"))?;
            self.advance_clock_with_motions(delay)?;
        }
        let mut finished: Vec<_> = self
            .motions
            .iter()
            .filter(|(name, motion)| {
                motion.deadline <= self.clock_ms && self.objects[*name].number(PAUSED, 0) == 0
            })
            .map(|(name, _)| name.clone())
            .collect();
        finished.sort_unstable_by_key(|name| self.objects[name].sequence);
        for name in finished {
            let motion = self.motions.remove(&name).unwrap();
            self.remove_object(&name);
            if let Some(target) = self.objects.get_mut(&motion.target) {
                target.set_property(motion.property, motion.value);
            }
        }
        let timer = self
            .timers
            .iter()
            .filter(|(name, deadline)| {
                **deadline <= self.clock_ms && timer_active(&self.objects[*name])
            })
            .min_by_key(|(name, deadline)| (**deadline, self.objects[*name].sequence));
        self.frame.pc -= 1;
        if let Some((name, _)) = timer {
            let name = name.clone();
            let timer = &self.objects[&name];
            let callback = property_string(&timer.properties, TIMER_CALLBACK)?;
            if timer.number(AUTOSCRAP, 0) != 0 {
                self.remove_object(&name);
            } else {
                self.timers
                    .insert(name.clone(), self.clock_ms + timer_delay(timer));
            }
            if !callback.is_empty() {
                self.invoke(&callback, &name, Vec::new())?;
            }
        }
        Ok(true)
    }

    /// Advance the VM clock by `duration_ms`, sampling intermediate frames for any
    /// active unpaused `PropertyMotion` at `TRANSITION_FRAME_MS` granularity.
    fn advance_clock_with_motions(&mut self, duration_ms: u32) -> Result<bool, ScriptError> {
        if duration_ms == 0 {
            return self.record_timed_frame(0, Vec::new());
        }
        let target_ms = self.clock_ms + u64::from(duration_ms);
        let mut active: Vec<String> = self
            .motions
            .iter()
            .filter(|(name, motion)| {
                self.objects
                    .get(*name)
                    .is_some_and(|object| object.number(PAUSED, 0) == 0)
                    && motion.deadline > self.clock_ms
                    && motion.start_ms < target_ms
            })
            .map(|(name, _)| name.clone())
            .collect();
        if active.is_empty() {
            return self.record_timed_frame(duration_ms, Vec::new());
        }
        active.sort_unstable_by_key(|name| self.objects[name].sequence);
        let room = TIMED_FRAME_LIMIT
            .saturating_sub(self.scene.timed_frames.len())
            .max(1);
        let steps = (duration_ms / TRANSITION_FRAME_MS)
            .clamp(1, TRANSITION_FRAME_LIMIT)
            .min(room as u32)
            .max(1);
        let base = duration_ms / steps;
        let mut all_merged = true;
        for step in 0..steps {
            let dt = if step + 1 == steps {
                duration_ms - base * (steps - 1)
            } else {
                base
            };
            let sample_ms = self.clock_ms + u64::from(dt);
            for name in &active {
                let Some(motion) = self.motions.get(name) else {
                    continue;
                };
                let span = motion.deadline.saturating_sub(motion.start_ms);
                let progress = if span == 0 || sample_ms >= motion.deadline {
                    1.0
                } else {
                    (sample_ms.saturating_sub(motion.start_ms) as f64) / (span as f64)
                };
                let eased = ease_motion(motion.move_type, progress);
                if let Some(interpolated) =
                    interpolate_motion_value(&motion.start_value, &motion.value, eased)
                {
                    let target_name = motion.target.clone();
                    let prop = motion.property;
                    if let Some(target) = self.objects.get_mut(&target_name) {
                        target.set_property(prop, interpolated);
                    }
                }
            }
            all_merged &= self.record_timed_frame(dt, Vec::new())?;
        }
        Ok(all_merged)
    }

    /// Returns true when the frame merged into the previous one (no visual change).
    fn record_timed_frame(
        &mut self,
        duration_ms: u32,
        wait_audio: Vec<u64>,
    ) -> Result<bool, ScriptError> {
        let total_ms: u64 = self
            .scene
            .timed_frames
            .iter()
            .map(|frame| u64::from(frame.duration_ms))
            .sum();
        if total_ms + u64::from(duration_ms) > TIMED_DURATION_LIMIT_MS {
            return Err(fail(
                "timed frames exceed five minutes between interactive scenes",
            ));
        }
        self.clock_ms += u64::from(duration_ms);
        self.variables
            .assign("@TickCount".into(), Value::Int(self.clock_ms as i32))?;
        self.update_background();
        self.update_messages();
        if let Some(previous) = self.scene.timed_frames.last_mut() {
            if self.audio.events.is_empty()
                && wait_audio.is_empty()
                && previous.wait_audio.is_empty()
                && previous.transition.is_none()
                && previous.background == self.scene.background
                && previous.image_layers == self.scene.image_layers
                && previous.text == self.scene.text
                && previous.message_layers == self.scene.message_layers
            {
                previous.duration_ms += duration_ms;
                return Ok(true);
            }
        }
        if self.scene.timed_frames.len() >= TIMED_FRAME_LIMIT {
            // Pathological animation sequences: hold the last recorded visual and
            // keep advancing time instead of aborting the scene.
            if let Some(previous) = self.scene.timed_frames.last_mut() {
                previous.duration_ms += duration_ms;
                previous.wait_audio.extend(wait_audio);
            }
            self.warn("timed frame budget reached; later animation frames were skipped");
            return Ok(false);
        }
        self.update_movies();
        self.scene.timed_frames.push(TimedFrame {
            duration_ms,
            background: self.scene.background.clone(),
            image_layers: self.scene.image_layers.clone(),
            text: self.scene.text.clone(),
            message_layers: self.scene.message_layers.clone(),
            movies: self.scene.movies.clone(),
            audio: self.audio.loops(),
            audio_events: std::mem::take(&mut self.audio.events),
            audio_sequence: self.audio.sequence,
            wait_audio,
            transition: None,
        });
        Ok(false)
    }

    /// Replace the single post-Flip static frame with a crossfade or wipe sequence.
    /// Falls back to the previous static behavior when the timed frame budget or
    /// the duration limit cannot accommodate the transition.
    fn record_transition(
        &mut self,
        old_background: &Option<String>,
        old_layers: &[ImageLayer],
        duration_ms: u32,
        spec: &FlipSpec,
    ) -> Result<(), ScriptError> {
        let count = (duration_ms / TRANSITION_FRAME_MS).clamp(2, TRANSITION_FRAME_LIMIT);
        if duration_ms < count {
            return self.record_timed_frame(duration_ms, Vec::new()).map(|_| ());
        }
        let total_ms: u64 = self
            .scene
            .timed_frames
            .iter()
            .map(|frame| u64::from(frame.duration_ms))
            .sum();
        let room = TIMED_FRAME_LIMIT.saturating_sub(self.scene.timed_frames.len());
        if total_ms + u64::from(duration_ms) > TIMED_DURATION_LIMIT_MS || count as usize > room {
            return self.record_timed_frame(duration_ms, Vec::new()).map(|_| ());
        }
        let frames = transition_scene_frames(
            old_background.as_deref(),
            old_layers,
            &self.scene,
            duration_ms,
            spec,
        );
        if frames.len() > room {
            return self.record_timed_frame(duration_ms, Vec::new()).map(|_| ());
        }
        self.clock_ms += u64::from(duration_ms);
        self.variables
            .assign("@TickCount".into(), Value::Int(self.clock_ms as i32))?;
        let audio = self.audio.loops();
        let audio_events = std::mem::take(&mut self.audio.events);
        let audio_sequence = self.audio.sequence;
        for (index, frame) in frames.into_iter().enumerate() {
            self.scene.timed_frames.push(TimedFrame {
                duration_ms: frame.duration_ms,
                background: None,
                image_layers: frame.image_layers,
                text: self.scene.text.clone(),
                message_layers: self.scene.message_layers.clone(),
                movies: self.scene.movies.clone(),
                audio: audio.clone(),
                audio_events: if index == 0 {
                    audio_events.clone()
                } else {
                    Vec::new()
                },
                audio_sequence,
                wait_audio: Vec::new(),
                transition: frame.transition,
            });
        }
        Ok(())
    }

    /// Commit one message page into the backlog buffer (drives GetHistoryCount).
    fn commit_history(&mut self) -> Result<(), ScriptError> {
        let speaker = self.pending_history_speaker.take();
        let text = std::mem::take(&mut self.pending_history_text);
        let spans = std::mem::take(&mut self.pending_history_spans);
        let spans = if spans.iter().any(|span| !span.is_plain()) {
            spans
        } else {
            Vec::new()
        };
        if !text.is_empty() || speaker.is_some() || !spans.is_empty() {
            let max_entries = self
                .history_limits
                .values()
                .copied()
                .filter(|&limit| limit > 0)
                .max()
                .map_or(HISTORY_LIMIT, |limit| (limit as usize).min(HISTORY_LIMIT));
            self.history.push(HistoryEntry {
                speaker,
                text,
                spans,
            });
            if self.history.len() > max_entries {
                let drop_count = self.history.len() - max_entries;
                self.history.drain(..drop_count);
            }
        }
        self.history_count = self.history_count.saturating_add(1);
        self.variables
            .assign("@HistoryCount".into(), Value::Int(self.history_count))
    }

    fn call_history(
        &mut self,
        target: String,
        index: i32,
        count: i32,
        cut_break: bool,
        format_name: String,
    ) -> Result<(), ScriptError> {
        let effective_target = if !target.is_empty() {
            target
        } else if let Some(mapped) = self.history_formats.get(&format_name) {
            mapped.clone()
        } else {
            String::new()
        };
        let is_message_box = !effective_target.is_empty()
            && self
                .objects
                .get(&effective_target)
                .is_some_and(|object| object.kind == ObjectKind::Message);
        if !is_message_box {
            self.pending_backlog = Some(BacklogRequest {
                index,
                count,
                cut_break,
                format_name: (!format_name.is_empty()).then_some(format_name),
            });
            return Ok(());
        }
        let total = self.history.len();
        let start = if index < 0 {
            total.saturating_sub(index.unsigned_abs() as usize)
        } else {
            (index as usize).min(total)
        };
        let take = if count <= 0 {
            total.saturating_sub(start)
        } else {
            (count as usize).min(total.saturating_sub(start))
        };
        let slice = self.history[start..start + take].to_vec();
        let separator = if cut_break { "\n" } else { "\n\n" };
        if let Some(object) = self.objects.get_mut(&effective_target) {
            object.message_text.clear();
            object.message_spans.clear();
            object.indent_level = 0;
            object.div_align = None;
            object.div_pad_left = 0;
            object.div_pad_right = 0;
            object.div_no_height = false;
            object.properties.insert(0x30, Value::Flag(true));
            for (i, entry) in slice.iter().enumerate() {
                if i > 0 {
                    append(&mut object.message_text, separator)?;
                    object.message_spans.push(MessageSpan {
                        text: separator.to_owned(),
                        ..MessageSpan::default()
                    });
                }
                if let Some(speaker) = &entry.speaker {
                    if !speaker.is_empty() {
                        append(&mut object.message_text, speaker)?;
                        append(&mut object.message_text, "\n")?;
                        object.message_spans.push(MessageSpan {
                            text: format!("{speaker}\n"),
                            bold: true,
                            ..MessageSpan::default()
                        });
                    }
                }
                if !entry.text.is_empty() {
                    append(&mut object.message_text, &entry.text)?;
                }
                if !entry.spans.is_empty() {
                    object.message_spans.extend(entry.spans.iter().cloned());
                } else if !entry.text.is_empty() {
                    object.message_spans.push(MessageSpan {
                        text: entry.text.clone(),
                        ..MessageSpan::default()
                    });
                }
            }
        }
        Ok(())
    }

    /// PCReset (0x28) / Reset (0x29). Both jump to the target page; `full` (0x29)
    /// drops every component, variable and stack frame, while `all_clear` (either
    /// opcode) only drops the call stack and its local variable frames.
    fn reset(&mut self, target: &Target, all_clear: bool, full: bool) -> Result<(), ScriptError> {
        let (path, pc) = self.destination(target)?;
        if full {
            self.calls.clear();
            self.variables.clear();
            self.objects.clear();
            self.menus.clear();
            self.timers.clear();
            self.motions.clear();
            self.presented_menu = None;
            self.presented_text_input = None;
            self.presented_buttons = None;
            self.parked_at_wait = false;
            self.idle_event_loop = false;
            self.audio.stop_all();
            self.scene.title = None;
            self.scene.text.clear();
            self.scene.message_layers = None;
            self.scene.image_layers.clear();
            self.scene.movies.clear();
            self.scene.background = None;
            self.scene.choices.clear();
            self.scene.choice_images.clear();
            self.scene.choice_menu = None;
            self.scene.sliders.clear();
            self.scene.timed_frames.clear();
            self.history_count = 0;
            self.history.clear();
            self.history_formats.clear();
            self.pending_history_speaker = None;
            self.pending_history_text.clear();
            self.pending_history_spans.clear();
            self.pending_backlog = None;
            self.text_links.clear();
            self.scene.text_links.clear();
            self.scene.history.clear();
            self.scene.backlog_request = None;
            self.ime_opened.clear();
            self.cinema_props.clear();
            init_variables(&mut self.variables)?;
            if !self.project_title.is_empty() {
                self.variables
                    .assign("@Title".into(), Value::Str(self.project_title.clone()))?;
            }
            for (name, value) in self.project_values.clone() {
                self.variables.assign(name, value)?;
            }
            self.variables
                .assign("@ScrWidth".into(), Value::Int(self.scene.canvas_width))?;
            self.variables
                .assign("@ScrHeight".into(), Value::Int(self.scene.canvas_height))?;
            self.frame.args = Arc::new(Vec::new());
            self.frame.result.clear();
            self.set_arguments()?;
        } else if all_clear {
            self.calls.clear();
            self.variables.clear_frames();
            self.set_arguments()?;
        }
        self.frame.path = path;
        self.frame.pc = pc;
        self.frame.branches.clear();
        self.frame.writing = None;
        self.frame.pending_callback = None;
        self.frame.wait_deadline = None;
        Ok(())
    }

    fn write(&mut self, mut run: TextRun, text: &[Word]) -> Result<bool, ScriptError> {
        if run.clear_before {
            self.clear_text(&run.target);
            run.clear_before = false;
        }
        while let Some(word) = text.get(run.next) {
            run.next += 1;
            let word = match word {
                Word::Conditional(target, word)
                    if matches_tpword_target(target.as_ref(), &run.target) =>
                {
                    word.as_ref()
                }
                Word::Conditional(_, _) => continue,
                word => word,
            };
            match word {
                Word::Text(value) => {
                    self.append_styled_text(&run.target, value, None, 0, None)?;
                    run.wrote = true;
                }
                Word::StyledText {
                    text: value,
                    style,
                    speed,
                    link,
                } => {
                    self.append_styled_text(
                        &run.target,
                        value,
                        style.as_deref(),
                        *speed,
                        link.as_ref(),
                    )?;
                    run.wrote = true;
                }
                Word::Variable(name) => {
                    // A missing inline variable must not abort the dialogue page.
                    // Dynamic names (the name-database lookups this game uses for
                    // character names) evaluate the stored LiveNovel expression.
                    let dynamic = name.contains('(');
                    match self.resolve_word_value(name).string() {
                        Ok(value) => {
                            let value = word_name_text(value, dynamic);
                            if !value.is_empty() {
                                self.append_styled_text(&run.target, &value, None, 0, None)?;
                                run.wrote = true;
                            }
                        }
                        Err(error) => {
                            self.warn(format!("inline variable {name:?} ignored: {error}"))
                        }
                    }
                }
                Word::StyledVariable { name, style, link } => {
                    let dynamic = name.contains('(');
                    match self.resolve_word_value(name).string() {
                        Ok(value) => {
                            let value = word_name_text(value, dynamic);
                            if !value.is_empty() {
                                self.append_styled_text(
                                    &run.target,
                                    &value,
                                    style.as_deref(),
                                    0,
                                    link.as_ref(),
                                )?;
                                run.wrote = true;
                            }
                        }
                        Err(error) => {
                            self.warn(format!("inline variable {name:?} ignored: {error}"))
                        }
                    }
                }
                Word::VarExpr { expr, style, link } => {
                    match self.eval(expr).and_then(|v| v.string()) {
                        Ok(value) => {
                            if !value.is_empty() {
                                self.append_styled_text(
                                    &run.target,
                                    &value,
                                    style.as_deref(),
                                    0,
                                    link.as_ref(),
                                )?;
                                run.wrote = true;
                            }
                        }
                        Err(error) => {
                            self.warn(format!("inline variable expression ignored: {error}"))
                        }
                    }
                }
                Word::Image(image) => {
                    self.append_inline_image(&run.target, image)?;
                    run.wrote = true;
                }
                Word::Line => {
                    self.append_styled_text(&run.target, "\n", None, 0, None)?;
                    run.wrote = true;
                }
                Word::Clear => {
                    self.clear_text(&run.target);
                    run.wrote = false;
                }
                Word::Page if self.scene.text.is_empty() && !run.wrote => {}
                Word::Page | Word::Pause => {
                    if run.wrote {
                        self.commit_history()?;
                        run.wrote = false;
                    }
                    run.clear_before = matches!(word, Word::Page);
                    if run.next == text.len() {
                        run.wait_at_end = false;
                    }
                    self.frame.writing = Some(run);
                    return Ok(true);
                }
                Word::Event(event) if !event.is_empty() => {
                    let spec = self
                        .objects
                        .get(&run.target)
                        .map(|object| property_string(&object.properties, 0x22))
                        .transpose()?
                        .unwrap_or_default();
                    if !spec.is_empty() {
                        let sender = run.target.clone();
                        let args = event
                            .trim_start_matches('\x01')
                            .split_terminator("\r\n")
                            .map(|arg| Value::Str(arg.to_owned()))
                            .collect();
                        self.frame.writing = Some(run);
                        self.invoke(&spec, &sender, args)?;
                        return Ok(false);
                    }
                }
                Word::Event(_) => {}
                // History-only glyphs (0x0A) belong to the backlog (typically character
                // names via dynamic database calls) and must not leak into the main box.
                Word::History(name) => {
                    let dynamic = name.contains('(');
                    let text = word_name_text(
                        self.resolve_word_value(name).string().unwrap_or_default(),
                        dynamic,
                    );
                    if !text.is_empty() {
                        match &mut self.pending_history_speaker {
                            Some(existing) => {
                                let _ = append(existing, &text);
                            }
                            None => self.pending_history_speaker = Some(text),
                        }
                    }
                }
                Word::HistoryExpr(expr) => {
                    let text = self
                        .eval(expr)
                        .and_then(|v| v.string())
                        .unwrap_or_default();
                    if !text.is_empty() {
                        match &mut self.pending_history_speaker {
                            Some(existing) => {
                                let _ = append(existing, &text);
                            }
                            None => self.pending_history_speaker = Some(text),
                        }
                    }
                }
                Word::Div {
                    align,
                    padleft,
                    padright,
                    noheight,
                } => {
                    if let Some(object) = self
                        .objects
                        .get_mut(&run.target)
                        .filter(|object| object.kind == ObjectKind::Message)
                    {
                        object.div_align = match align {
                            1 => Some("left".into()),
                            2 => Some("right".into()),
                            3 => Some("center".into()),
                            _ => None,
                        };
                        object.div_pad_left = (*padleft).max(0);
                        object.div_pad_right = (*padright).max(0);
                        object.div_no_height = *noheight != 0;
                    }
                }
                Word::Indent => {
                    if let Some(object) = self
                        .objects
                        .get_mut(&run.target)
                        .filter(|object| object.kind == ObjectKind::Message)
                    {
                        object.indent_level = object.indent_level.saturating_add(1);
                    }
                    // Keep the legacy space in flattened `scene.text` for summary/test compatibility.
                    append(&mut self.scene.text, " ")?;
                    if let Some(object) = self
                        .objects
                        .get_mut(&run.target)
                        .filter(|object| object.kind == ObjectKind::Message)
                    {
                        append(&mut object.message_text, " ")?;
                    }
                    run.wrote = true;
                }
                Word::Undent => {
                    if let Some(object) = self
                        .objects
                        .get_mut(&run.target)
                        .filter(|object| object.kind == ObjectKind::Message)
                    {
                        object.indent_level = object.indent_level.saturating_sub(1);
                    }
                }
                Word::Conditional(_, _) => {}
                Word::Unsupported(feature) => {
                    self.warn(format!("TpWord {feature} ignored in message text"));
                }
            }
        }
        if run.wrote {
            self.commit_history()?;
            run.wrote = false;
        }
        if run.wait_at_end {
            run.wait_at_end = false;
            run.clear_before = true;
            self.frame.writing = Some(run);
            return Ok(true);
        }
        if let Some(object) = self.objects.get_mut(&run.target) {
            object.properties.insert(0x8b, Value::Flag(false));
        }
        Ok(false)
    }

    /// Resolve a TpWord VAR/HISTCHAR name. A plain name is a variable (including
    /// a subscripted reference); a dynamic name is a LiveNovel expression whose
    /// value is the text to display, such as the DBDirectGetStr name-database
    /// lookups this game's localized scripts store in TpWord names.
    fn resolve_word_value(&mut self, name: &str) -> Value {
        let value = self.resolve_word_value_inner(name);
        for note in self.variables.take_pending() {
            self.warn(note);
        }
        value
    }

    fn resolve_word_value_inner(&mut self, name: &str) -> Value {
        if let Ok(value) = self.variables.get(name) {
            return value.clone();
        }
        if let Some(expression) = NameExpression::parse(name) {
            let variables = &self.variables;
            let database = &mut self.database;
            let resources = &self.text_resources;
            let mut engine = |opcode: u8, args: &[Value]| -> Result<Value, ScriptError> {
                match database.evaluate(opcode, args, resources)? {
                    Some(value) => Ok(value),
                    None => Err(fail(format!(
                        "unsupported TpWord name function {opcode:#04x}"
                    ))),
                }
            };
            if let Ok(value) = expression.eval(variables, &mut engine) {
                return value;
            }
        }
        // Fall back to the legacy literal lookup, which warns for unknown names.
        self.variables.read(name).unwrap_or_default()
    }

    fn clear_text(&mut self, target: &str) {
        self.scene.text.clear();
        self.pending_history_speaker = None;
        self.pending_history_text.clear();
        self.pending_history_spans.clear();
        self.text_links.retain(|link| link.target != target);
        if let Some(object) = self.objects.get_mut(target) {
            object.message_text.clear();
            object.message_spans.clear();
            object.indent_level = 0;
            object.div_align = None;
            object.div_pad_left = 0;
            object.div_pad_right = 0;
            object.div_no_height = false;
        }
    }

    fn register_text_link(&mut self, target: &str, link: Option<&TextLink>) -> Option<usize> {
        let link = link?;
        if link.event.is_empty() && link.label.is_empty() {
            return None;
        }
        if let Some(existing) = self.text_links.iter().find(|entry| {
            entry.target == target && entry.event == link.event && entry.label == link.label
        }) {
            return Some(existing.index);
        }
        if self.text_links.len() >= 256 {
            return None;
        }
        let index = self
            .text_links
            .iter()
            .map(|entry| entry.index + 1)
            .max()
            .unwrap_or(0);
        self.text_links.push(TextLinkTarget {
            index,
            target: target.to_owned(),
            event: link.event.clone(),
            label: link.label.clone(),
        });
        Some(index)
    }

    fn append_styled_text(
        &mut self,
        target: &str,
        value: &str,
        style: Option<&TextDecorator>,
        speed_ms: u32,
        link: Option<&TextLink>,
    ) -> Result<(), ScriptError> {
        // The original flattened text drives the checkpoint signature and replay pauses.
        append(&mut self.scene.text, value)?;
        append(&mut self.pending_history_text, value)?;
        let link_index = self.register_text_link(target, link);
        if let Some(object) = self
            .objects
            .get_mut(target)
            .filter(|object| object.kind == ObjectKind::Message)
        {
            append(&mut object.message_text, value)?;
            let pad_left = object
                .div_pad_left
                .saturating_add((object.indent_level.min(32) as i32) * 16);
            let mut span = MessageSpan {
                text: value.to_owned(),
                speed_ms,
                align: object.div_align.clone(),
                pad_left,
                pad_right: object.div_pad_right,
                no_height: object.div_no_height,
                link_index,
                ..MessageSpan::default()
            };
            if let Some(dec) = style {
                span.color = dec
                    .color
                    .and_then(color_rgb)
                    .map(|rgb| format!("#{rgb:06X}"));
                span.shadow_color = dec
                    .shadow_color
                    .and_then(color_rgb)
                    .map(|rgb| format!("#{rgb:06X}"));
                span.outline_color = dec
                    .outline_color
                    .and_then(color_rgb)
                    .map(|rgb| format!("#{rgb:06X}"));
                span.font_size = dec.font_size;
                span.font_family = dec.font_family.clone();
                span.bold = dec.bold;
                span.italic = dec.italic;
                span.underline = dec.underline;
                span.strikeout = dec.strikeout;
                span.ruby = dec.ruby.clone();
            }
            if let Some(last) = self
                .pending_history_spans
                .last_mut()
                .filter(|last| last.same_style(&span))
            {
                append(&mut last.text, value)?;
            } else {
                self.pending_history_spans.push(span.clone());
            }
            if let Some(last) = object
                .message_spans
                .last_mut()
                .filter(|last| last.same_style(&span))
            {
                append(&mut last.text, value)?;
            } else {
                object.message_spans.push(span);
            }
        }
        Ok(())
    }

    fn append_inline_image(
        &mut self,
        target: &str,
        image: &InlineImage,
    ) -> Result<(), ScriptError> {
        if image.source.is_empty() {
            return Ok(());
        }
        let link_index = self.register_text_link(target, image.link.as_ref());
        if let Some(object) = self
            .objects
            .get_mut(target)
            .filter(|object| object.kind == ObjectKind::Message)
        {
            let pad_left = object
                .div_pad_left
                .saturating_add((object.indent_level.min(32) as i32) * 16);
            let align = match image.align {
                3 => Some("center".into()),
                4 => Some("top".into()),
                5 => Some("bottom".into()),
                _ => None,
            };
            object.message_spans.push(MessageSpan {
                speed_ms: image.speed,
                align: object.div_align.clone(),
                pad_left,
                pad_right: object.div_pad_right,
                image: Some(InlineSpanImage {
                    source: image.source.clone(),
                    align,
                    hover_source: image.hover_source.clone(),
                    down_source: image.down_source.clone(),
                    margin_left: image.margin_left,
                    margin_right: image.margin_right,
                    margin_top: image.margin_top,
                    margin_bottom: image.margin_bottom,
                }),
                link_index,
                ..MessageSpan::default()
            });
        }
        Ok(())
    }
}

/// Name-database text rows end with a literal `\n` escape; strip it (and the
/// surrounding whitespace) from dynamic TpWord names before display.
fn word_name_text(text: String, dynamic: bool) -> String {
    if dynamic {
        text.trim_end_matches("\\n").trim_end().to_owned()
    } else {
        text
    }
}

fn init_variables(variables: &mut Variables) -> Result<(), ScriptError> {
    for name in ["@KeyPush", "@KeyClick", "@KeyRepeat"] {
        variables.assign(name.into(), Value::Array(Arc::new(Vec::new())))?;
    }
    for name in [
        "@LClick",
        "@RClick",
        "@HistoryCount",
        "@ParamCount",
        "@StackCount",
        "@TickCount",
        "@PCTickCount",
        "@MouseX",
        "@MouseY",
        "@TextDelay",
    ] {
        variables.assign(name.into(), Value::Int(0))?;
    }
    variables.assign("@HistoryMaxCount".into(), Value::Int(100))?;
    // The runtime exposes one display mode: the current canvas. Predefining these
    // keeps the game's display-mode option screen functional.
    variables.assign("@DisplayModeCount".into(), Value::Int(1))?;
    variables.assign("@DisplayModeIndex".into(), Value::Int(0))?;
    // LiveNovel mathematical and TDateTime constants.
    variables.assign("@Pi".into(), Value::Float(std::f64::consts::PI))?;
    variables.assign("@1Hour".into(), Value::Float(1.0 / 24.0))?;
    variables.assign("@1Min".into(), Value::Float(1.0 / 1440.0))?;
    variables.assign("@1Sec".into(), Value::Float(1.0 / 86400.0))?;
    // System flags and strings.
    variables.assign("@SoundON".into(), Value::Flag(true))?;
    variables.assign("@FullScr".into(), Value::Flag(false))?;
    variables.assign("@CGDither".into(), Value::Flag(false))?;
    variables.assign("@IsDebug".into(), Value::Flag(false))?;
    for name in ["@Sender", "@Title", "@Cursor", "@Fonts", "@FixedFonts"] {
        variables.assign(name.into(), Value::Str(String::new()))?;
    }
    variables.assign("@ParamStr".into(), Value::Array(Arc::new(Vec::new())))?;
    variables.assign("@Result".into(), Value::Empty)?;
    // The original save UI builds its caption from the system clock. Values are
    // captured once per session so replaying the same input history stays stable.
    let (year, month, day, hour, minute, second, week) = local_time();
    for (name, value) in [
        ("@Year", year),
        ("@Month", month),
        ("@Day", day),
        ("@Hour", hour),
        ("@Min", minute),
        ("@Sec", second),
        ("@Week", week),
    ] {
        variables.assign(name.into(), Value::Int(value))?;
    }
    Ok(())
}

/// Local calendar time exposed through LiveNovel's `@Year`/`@Month`/... system
/// variables. `@Week` uses LiveNovel's documented 1 (Sunday) .. 7 (Saturday) range.
#[cfg(unix)]
fn local_time() -> (i32, i32, i32, i32, i32, i32, i32) {
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    let time = unsafe {
        let now = libc::time(std::ptr::null_mut());
        if libc::localtime_r(&now, tm.as_mut_ptr()).is_null() {
            return (1970, 1, 1, 0, 0, 0, 5);
        }
        tm.assume_init()
    };
    (
        time.tm_year + 1900,
        time.tm_mon + 1,
        time.tm_mday,
        time.tm_hour,
        time.tm_min,
        time.tm_sec,
        time.tm_wday + 1,
    )
}

#[cfg(not(unix))]
fn local_time() -> (i32, i32, i32, i32, i32, i32, i32) {
    use std::time::{SystemTime, UNIX_EPOCH};
    let Ok(elapsed) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return (1970, 1, 1, 0, 0, 0, 5);
    };
    let secs = elapsed.as_secs() as i64;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400) as i32;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    // 1970-01-01 was Thursday (day 4 in 0=Sun..6=Sat => 5 in 1=Sun..7=Sat).
    let week = ((days + 4).rem_euclid(7) as i32) + 1;
    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as i32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as i32;
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m, d, hour, minute, second, week)
}

const MAX_TILES: usize = 256;
const SCROLL_X: usize = 0x6e;
const SCROLL_Y: usize = 0x6f;
const GLYPH_WIDTH: usize = 0x83;
const GLYPH_HEIGHT: usize = 0x84;
const THUMB_SOURCE: usize = 0x7a;
const MIN_VALUE: usize = 0x7c;
const MAX_VALUE: usize = 0x7d;
const CURRENT_VALUE: usize = 0x7e;
const ORIENTATION: usize = 0x7f;
const ON_RELEASE: usize = 0x89;
const BAR_SIZE: usize = 0x9e;
const TRACK_COLOR: u32 = 0x505050;
const THUMB_COLOR: u32 = 0xe0e0e0;
const GAUGE_COLOR: u32 = 0xc0c0c0;

/// Expand a tiled surface into one clipped image layer per glyph cell. Every
/// layer draws SOURCE at the same origin; its clip window selects the glyph.
fn tile_layers(object: &Object, left: i32, top: i32) -> Vec<ImageLayer> {
    let Some(source) = object.source() else {
        return Vec::new();
    };
    let glyph_width = object.number(GLYPH_WIDTH, 0).max(1);
    let glyph_height = object.number(GLYPH_HEIGHT, 0).max(1);
    let width = object.number(6, 0);
    let height = object.number(7, 0);
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let opacity = object.number(0x0c, 255).clamp(0, 255) as u8;
    let scroll_x = object.number(SCROLL_X, 0).rem_euclid(glyph_width);
    let scroll_y = object.number(SCROLL_Y, 0).rem_euclid(glyph_height);
    let columns = (width.saturating_add(scroll_x) + glyph_width - 1) / glyph_width;
    let rows = (height.saturating_add(scroll_y) + glyph_height - 1) / glyph_height;
    let origin_left = left.saturating_sub(scroll_x);
    let origin_top = top.saturating_sub(scroll_y);
    if (columns as usize).saturating_mul(rows as usize) > MAX_TILES {
        // Too many glyphs: fall back to a single clipped copy of SOURCE.
        return vec![ImageLayer {
            left,
            top,
            opacity,
            clip: Some([left, top, width, height]),
            content: LayerContent::Image {
                source: source.to_owned(),
                frame: None,
                frames: None,
            },
        }];
    }
    let mut layers = Vec::with_capacity((columns * rows) as usize);
    for row in 0..rows {
        for column in 0..columns {
            let tile_left = left + column * glyph_width - scroll_x;
            let tile_top = top + row * glyph_height - scroll_y;
            let x0 = tile_left.max(left);
            let y0 = tile_top.max(top);
            let x1 = tile_left.saturating_add(glyph_width).min(left + width);
            let y1 = tile_top.saturating_add(glyph_height).min(top + height);
            if x1 <= x0 || y1 <= y0 {
                continue;
            }
            layers.push(ImageLayer {
                left: origin_left,
                top: origin_top,
                opacity,
                clip: Some([x0, y0, x1 - x0, y1 - y0]),
                content: LayerContent::Image {
                    source: source.to_owned(),
                    frame: None,
                    frames: None,
                },
            });
        }
    }
    layers
}

/// Static Slider/Gauge/Scrollbar rendering: a track layer plus a thumb (or a
/// proportional fill for gauges). No interaction is modelled.
fn bar_layers(object: &Object, left: i32, top: i32, kind: ObjectKind) -> Vec<ImageLayer> {
    let opacity = object.number(0x0c, 255).clamp(0, 255) as u8;
    let vertical = object.number(ORIENTATION, 0) == 1;
    let minimum = object.number(MIN_VALUE, 0);
    let maximum = object.number(MAX_VALUE, 100);
    let value = object.number(CURRENT_VALUE, 0);
    let bar_size = object.number(BAR_SIZE, 16).max(1);
    let default_width = if vertical { bar_size } else { 100 };
    let default_height = if vertical { 100 } else { bar_size };
    let width = object.number(6, default_width).max(0);
    let height = object.number(7, default_height).max(0);
    if width <= 0 || height <= 0 {
        return Vec::new();
    }
    let fraction = if maximum <= minimum {
        0.0
    } else {
        f64::from(value.saturating_sub(minimum)) / f64::from(maximum - minimum)
    }
    .clamp(0.0, 1.0);
    let mut layers = Vec::new();
    match object.source() {
        Some(source) => layers.push(ImageLayer {
            left,
            top,
            opacity,
            clip: Some([left, top, width, height]),
            content: LayerContent::Image {
                source: source.to_owned(),
                frame: None,
                frames: None,
            },
        }),
        None => layers.push(ImageLayer {
            left,
            top,
            opacity,
            clip: None,
            content: LayerContent::Fill {
                fill_rgb: TRACK_COLOR,
                width,
                height,
            },
        }),
    }
    if kind == ObjectKind::Gauge {
        let (fill_width, fill_height) = if vertical {
            (width, (f64::from(height) * fraction).round() as i32)
        } else {
            ((f64::from(width) * fraction).round() as i32, height)
        };
        if fill_width > 0 && fill_height > 0 {
            let fill_top = if vertical {
                top + height - fill_height
            } else {
                top
            };
            layers.push(ImageLayer {
                left,
                top: fill_top,
                opacity,
                clip: None,
                content: LayerContent::Fill {
                    fill_rgb: GAUGE_COLOR,
                    width: fill_width,
                    height: fill_height,
                },
            });
        }
        return layers;
    }
    let (thumb_left, thumb_top) = if vertical {
        let travel = f64::from((height - bar_size).max(0));
        (left, top + (travel * fraction).round() as i32)
    } else {
        let travel = f64::from((width - bar_size).max(0));
        (left + (travel * fraction).round() as i32, top)
    };
    let (thumb_width, thumb_height) = if vertical {
        (width, bar_size.min(height))
    } else {
        (bar_size.min(width), height)
    };
    match object.thumb_source() {
        Some(source) => layers.push(ImageLayer {
            left: thumb_left,
            top: thumb_top,
            opacity,
            clip: Some([thumb_left, thumb_top, thumb_width, thumb_height]),
            content: LayerContent::Image {
                source: source.to_owned(),
                frame: None,
                frames: None,
            },
        }),
        None => {
            if thumb_width > 0 && thumb_height > 0 {
                layers.push(ImageLayer {
                    left: thumb_left,
                    top: thumb_top,
                    opacity,
                    clip: None,
                    content: LayerContent::Fill {
                        fill_rgb: THUMB_COLOR,
                        width: thumb_width,
                        height: thumb_height,
                    },
                });
            }
        }
    }
    layers
}

/// Canonical integer slot from a compiled slot expression. LiveNovel save
/// slots are arbitrary integers; the bridge stores them as 0..=`MAX_SLOT`.
fn save_slot_number(value: &Value) -> Option<i32> {
    let number = match value {
        Value::Empty => return None,
        Value::Str(text) if text.trim().is_empty() => return None,
        _ => value.integer().ok()?,
    };
    (0..=MAX_SLOT).contains(&number).then_some(number)
}

fn script_key(path: &str) -> Result<String, ScriptError> {
    let mut path = key(path).map_err(fail)?;
    if path.ends_with(".lsc") {
        path.replace_range(path.len() - 1.., "b");
    }
    Ok(path)
}

/// LiveNovel `SaveScreen(name, width?, height?, back?, deleteFlag?) -> flag`.
///
/// The interface is not rendered by the VM: the request is queued for the host,
/// which captures the stage that was on screen before the next scene. A width or
/// height of 0 keeps that dimension at its original size. The delete flag is
/// accepted but ignored because screenshots are virtual, not files on disk.
fn screen_capture_request(args: &[Value]) -> Result<ScreenCapture, String> {
    let name = args
        .first()
        .ok_or_else(|| "SaveScreen (0x89) needs a filename; screenshot skipped".to_string())?
        .string()
        .map_err(|_| {
            "SaveScreen (0x89) filename is not a string; screenshot skipped".to_string()
        })?;
    if name.trim().is_empty() || name.contains('\0') {
        return Err("SaveScreen (0x89) filename is empty; screenshot skipped".to_string());
    }
    let dimension = |value: Option<&Value>| -> Result<i32, String> {
        let Some(value) = value else {
            return Ok(0);
        };
        let size = value.integer().map_err(|_| {
            "SaveScreen (0x89) size is not an integer; screenshot skipped".to_string()
        })?;
        if size < 0 {
            return Err("SaveScreen (0x89) size is negative; screenshot skipped".to_string());
        }
        Ok(size)
    };
    let width = dimension(args.get(1))?;
    let height = dimension(args.get(2))?;
    let back = match args.get(3) {
        Some(value) => value.truth().map_err(|_| {
            "SaveScreen (0x89) back flag is invalid; screenshot skipped".to_string()
        })?,
        None => false,
    };
    Ok(ScreenCapture {
        name,
        width,
        height,
        back,
        back_frame: None,
    })
}

fn compose_layers(
    objects: &HashMap<String, Object>,
    image_frames: &HashMap<String, u32>,
    suppressed_root: Option<&str>,
    on_back: bool,
    canvas_width: i32,
    canvas_height: i32,
) -> (Option<String>, Vec<ImageLayer>) {
    let root_parent = if on_back { "\x01" } else { "" };
    let mut layers: Vec<(i32, usize, Vec<ImageLayer>, bool)> = objects
        .iter()
        .filter_map(|(name, object)| {
            if suppressed_root
                .is_some_and(|root| component_root(objects, name) == Some(root))
                || !visible_on_buffer(objects, name, on_back)
            {
                return None;
            }
            let (left, top) = object_position(objects, name, 0);
            let object_layers = match object.kind {
                ObjectKind::Tile => tile_layers(object, left, top),
                ObjectKind::Slider | ObjectKind::Gauge | ObjectKind::Scrollbar => {
                    bar_layers(object, left, top, object.kind)
                }
                _ => object
                    .layer_content(image_frames, canvas_width, canvas_height)
                    .map(|content| ImageLayer {
                        left,
                        top,
                        opacity: object.number(0x0c, 255).clamp(0, 255) as u8,
                        clip: None,
                        content,
                    })
                    .into_iter()
                    .collect(),
            };
            if object_layers.is_empty() {
                return None;
            }
            let promotable = object.parent() == root_parent
                && !objects.values().any(|child| {
                    child.kind == ObjectKind::Message && child.parent() == name.as_str()
                });
            Some((
                object.number(0x0d, 0),
                object.sequence,
                object_layers,
                promotable,
            ))
        })
        .collect();
    layers.sort_unstable_by_key(|(priority, sequence, _, _)| (*priority, *sequence));
    let mut background = None;
    let mut image_layers = Vec::new();
    for (_, _, object_layers, promotable) in layers {
        for layer in object_layers {
            if promotable
                && image_layers.is_empty()
                && background.is_none()
                && layer.opacity == 255
                && layer.left == 0
                && layer.top == 0
                && layer.clip.is_none()
            {
                if let LayerContent::Image {
                    source,
                    frames: None,
                    ..
                } = &layer.content
                {
                    background = Some(source.clone());
                    continue;
                }
            }
            image_layers.push(layer);
        }
    }
    (background, image_layers)
}

fn compose_messages(
    objects: &HashMap<String, Object>,
    canvas_width: i32,
    canvas_height: i32,
    on_back: bool,
) -> Vec<MessageLayer> {
    let mut list: Vec<_> = objects
        .iter()
        .filter(|(_, object)| match object.kind {
            ObjectKind::Message | ObjectKind::Memo | ObjectKind::CgCaption => true,
            // The root caption is the scene title, not an on-screen label.
            ObjectKind::Caption => !object.parent().is_empty() && object.parent() != "\x01",
            _ => false,
        })
        .collect();
    list.sort_unstable_by_key(|(_, object)| (object.number(0x0d, 0), object.sequence));
    let mut messages = Vec::with_capacity(list.len());
    for (name, object) in list {
        let visible = visible_on_buffer(objects, name, on_back);
        if on_back && !visible {
            continue;
        }
        let (x, y) = object_position(objects, name, 0);
        let text = if object.kind == ObjectKind::Message {
            object.message_text.clone()
        } else {
            property_string(&object.properties, TEXT).unwrap_or_default()
        };
        let (width, height) = if object.kind == ObjectKind::Message {
            let parent = objects.get(object.parent());
            let parent_width = parent.map_or(canvas_width, |parent| parent.number(6, canvas_width));
            let parent_height =
                parent.map_or(canvas_height, |parent| parent.number(7, canvas_height));
            let width = object.number(6, parent_width.saturating_sub(object.number(4, 0)));
            let height = object.number(7, parent_height.saturating_sub(object.number(5, 0)));
            (width, height)
        } else {
            let width = object
                .number(6, 0)
                .max(0)
                .max(canvas_width.saturating_sub(x));
            let height = object
                .number(7, 0)
                .max(0)
                .max(canvas_height.saturating_sub(y));
            (width, height)
        };
        let spans = if object.kind == ObjectKind::Message
            && object.message_spans.iter().any(|span| !span.is_plain())
        {
            object.message_spans.clone()
        } else {
            Vec::new()
        };
        messages.push(MessageLayer {
            name: name.clone(),
            text,
            spans,
            x,
            y,
            width,
            height,
            visible,
            style: StageTextStyle::from_object(object),
        });
    }
    messages
}

fn capture_back_frame(
    objects: &HashMap<String, Object>,
    image_frames: &HashMap<String, u32>,
    suppressed_root: Option<&str>,
    canvas_width: i32,
    canvas_height: i32,
) -> Option<CaptureFrame> {
    let (background, image_layers) = compose_layers(
        objects,
        image_frames,
        suppressed_root,
        true,
        canvas_width,
        canvas_height,
    );
    let messages = compose_messages(objects, canvas_width, canvas_height, true);
    if background.is_none() && image_layers.is_empty() && messages.is_empty() {
        return None;
    }
    Some(CaptureFrame {
        background,
        image_layers,
        message_layers: (!messages.is_empty()).then_some(messages),
    })
}

/// LiveNovel `CopyFile(from, to) -> flag` between virtual files.
fn file_copy_request(args: &[Value]) -> Result<FileCopy, String> {
    let [from, to] = args else {
        return Err("CopyFile (0x9E) needs a source and destination; copy skipped".to_string());
    };
    let path = |value: &Value, role: &str| -> Result<String, String> {
        let path = value
            .string()
            .map_err(|_| format!("CopyFile (0x9E) {role} is not a string; copy skipped"))?;
        if path.trim().is_empty() || path.contains('\0') {
            return Err(format!("CopyFile (0x9E) {role} is empty; copy skipped"));
        }
        Ok(path)
    };
    Ok(FileCopy {
        from: path(from, "source")?,
        to: path(to, "destination")?,
    })
}

fn matches_tpword_target(condition: &str, target: &str) -> bool {
    let (negated, rest) = match condition.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, condition),
    };
    let matched = rest
        .split('\n')
        .map(|item| item.trim_end_matches('\r'))
        .filter(|item| !item.is_empty())
        .any(|item| item == target);
    if negated {
        !matched
    } else {
        matched
    }
}

fn rename_object_maps(
    objects: &mut HashMap<String, Object>,
    menus: &mut HashMap<String, MenuInput>,
    timers: &mut HashMap<String, u64>,
    motions: &mut HashMap<String, Motion>,
    audio: &mut Audio,
    presented_menu: &mut Option<String>,
    old_name: &str,
    new_name: String,
) {
    let Some(mut object) = objects.remove(old_name) else {
        return;
    };
    if objects.contains_key(&new_name) {
        remove_object_maps(objects, menus, timers, motions, audio, &new_name);
    }
    object.properties.insert(1, Value::Str(new_name.clone()));
    objects.insert(new_name.clone(), object);
    if let Some(menu) = menus.remove(old_name) {
        menus.insert(new_name.clone(), menu);
    }
    if let Some(deadline) = timers.remove(old_name) {
        timers.insert(new_name.clone(), deadline);
    }
    if let Some(motion) = motions.remove(old_name) {
        motions.insert(new_name.clone(), motion);
    }
    for motion in motions.values_mut() {
        if motion.target == old_name {
            motion.target = new_name.clone();
        }
    }
    for child in objects.values_mut() {
        if child.parent() == old_name {
            child.properties.insert(2, Value::Str(new_name.clone()));
        }
    }
    if presented_menu.as_deref() == Some(old_name) {
        *presented_menu = Some(new_name);
    }
}

fn remove_object_maps(
    objects: &mut HashMap<String, Object>,
    menus: &mut HashMap<String, MenuInput>,
    timers: &mut HashMap<String, u64>,
    motions: &mut HashMap<String, Motion>,
    audio: &mut Audio,
    name: &str,
) {
    let mut pending = vec![name.to_owned()];
    while let Some(name) = pending.pop() {
        menus.remove(&name);
        timers.remove(&name);
        motions.remove(&name);
        if objects.remove(&name).is_some() {
            audio.stop(&name, 0);
            let start = pending.len();
            pending.extend(
                objects
                    .iter()
                    .filter(|(_, object)| object.parent() == name)
                    .map(|(name, _)| name.clone()),
            );
            pending[start..].sort_unstable();
        }
    }
}

fn object_kind_type_id(kind: ObjectKind) -> i32 {
    match kind {
        ObjectKind::Message => 1,
        ObjectKind::Box => 2,
        ObjectKind::Timer => 3,
        ObjectKind::Movie => 4,
        ObjectKind::Particle => 5,
        ObjectKind::Fire => 6,
        ObjectKind::Tile => 7,
        ObjectKind::Image => 8,
        ObjectKind::Caption => 9,
        ObjectKind::CgCaption => 10,
        ObjectKind::Menu => 11,
        ObjectKind::Memo => 13,
        ObjectKind::Button => 14,
        ObjectKind::Edit => 15,
        ObjectKind::Sound => 17,
        ObjectKind::Slider => 18,
        ObjectKind::Scrollbar => 19,
        ObjectKind::Gauge => 20,
        ObjectKind::MapImg => 21,
        ObjectKind::Wave => 22,
        ObjectKind::Motion => 23,
        ObjectKind::Cinema => 16,
        ObjectKind::Cabinet => 0,
    }
}

fn object_kind_from_value(value: &Value) -> Result<Option<ObjectKind>, ScriptError> {
    if let Value::Str(name) = value {
        let trimmed = name.trim();
        if let Ok(code) = trimmed.parse::<i32>() {
            return object_kind_from_value(&Value::Int(code));
        }
        let upper = trimmed.to_ascii_uppercase();
        return Ok(match upper.as_str() {
            "MESSAGE" | "MESNEW" | "MESSAGEBOX" => Some(ObjectKind::Message),
            "BOX" | "BOXNEW" => Some(ObjectKind::Box),
            "TIMER" => Some(ObjectKind::Timer),
            "MOVIE" => Some(ObjectKind::Movie),
            "PARTICLE" | "PARTICLENEW" => Some(ObjectKind::Particle),
            "FIRE" | "FIRENEW" => Some(ObjectKind::Fire),
            "TILE" | "TILENEW" => Some(ObjectKind::Tile),
            "IMAGE" | "IMG" | "IMGNEW" => Some(ObjectKind::Image),
            "CAPTION" => Some(ObjectKind::Caption),
            "CGCAPTION" => Some(ObjectKind::CgCaption),
            "MENU" | "PREVMENU" | "PREVMENUNEW" => Some(ObjectKind::Menu),
            "MEMO" | "MEMONEW" => Some(ObjectKind::Memo),
            "BUTTON" => Some(ObjectKind::Button),
            "EDIT" | "EDITNEW" => Some(ObjectKind::Edit),
            "CINEMA" => Some(ObjectKind::Cinema),
            "SOUND" => Some(ObjectKind::Sound),
            "SLIDER" | "SLIDERNEW" => Some(ObjectKind::Slider),
            "SCROLLBAR" | "SCROLLBARNEW" => Some(ObjectKind::Scrollbar),
            "GAUGE" | "GAUGENEW" => Some(ObjectKind::Gauge),
            "MAPIMG" | "MAPIMGNEW" => Some(ObjectKind::MapImg),
            "WAVE" | "WAVENEW" => Some(ObjectKind::Wave),
            "MOTION" | "PROPMOTION" => Some(ObjectKind::Motion),
            _ => None,
        });
    }
    Ok(match value.integer()? {
        1 => Some(ObjectKind::Message),
        2 => Some(ObjectKind::Box),
        3 => Some(ObjectKind::Timer),
        4 => Some(ObjectKind::Movie),
        5 => Some(ObjectKind::Particle),
        6 => Some(ObjectKind::Fire),
        7 => Some(ObjectKind::Tile),
        8 => Some(ObjectKind::Image),
        9 => Some(ObjectKind::Caption),
        10 => Some(ObjectKind::CgCaption),
        11 | 12 => Some(ObjectKind::Menu),
        13 => Some(ObjectKind::Memo),
        14 => Some(ObjectKind::Button),
        15 => Some(ObjectKind::Edit),
        16 => Some(ObjectKind::Cinema),
        17 => Some(ObjectKind::Sound),
        18 => Some(ObjectKind::Slider),
        19 => Some(ObjectKind::Scrollbar),
        20 => Some(ObjectKind::Gauge),
        21 => Some(ObjectKind::MapImg),
        22 => Some(ObjectKind::Wave),
        23 => Some(ObjectKind::Motion),
        _ => None,
    })
}

fn property_index(value: &Value) -> Result<usize, ScriptError> {
    if let Value::Str(name) = value {
        if name.trim().parse::<i32>().is_ok() {
            return property_index(&Value::Int(value.integer()?));
        }
        let name = name.to_ascii_uppercase();
        let name = name.strip_prefix("PR_").unwrap_or(&name);
        // Complete PropertyType (0x01..=0xAD) mapping from pylivemaker lsb/core.py.
        return match name {
            "NAME" => Ok(0x01),
            "PARENT" => Ok(0x02),
            "SOURCE" => Ok(0x03),
            "LEFT" => Ok(0x04),
            "TOP" => Ok(0x05),
            "WIDTH" => Ok(0x06),
            "HEIGHT" => Ok(0x07),
            "ZOOMX" => Ok(0x08),
            "COLOR" => Ok(0x09),
            "BORDERWIDTH" => Ok(0x0a),
            "BORDERCOLOR" => Ok(0x0b),
            "ALPHA" => Ok(0x0c),
            "PRIORITY" => Ok(0x0d),
            "OFFSETX" => Ok(0x0e),
            "OFFSETY" => Ok(0x0f),
            "FONTNAME" => Ok(0x10),
            "FONTHEIGHT" => Ok(0x11),
            "FONTSTYLE" => Ok(0x12),
            "LINESPACE" => Ok(0x13),
            "FONTCOLOR" => Ok(0x14),
            "FONTLINKCOLOR" => Ok(0x15),
            "FONTBORDERCOLOR" => Ok(0x16),
            "FONTHOVERCOLOR" => Ok(0x17),
            "FONTHOVERSTYLE" => Ok(0x18),
            "HOVERCOLOR" => Ok(0x19),
            "ANTIALIAS" => Ok(0x1a),
            "DELAY" => Ok(0x1b),
            "PAUSED" => Ok(0x1c),
            "VOLUME" => Ok(0x1d),
            "REPEAT" => Ok(0x1e),
            "BALANCE" => Ok(0x1f),
            "ANGLE" => Ok(0x20),
            "ONPLAYING" => Ok(0x21),
            "ONNOTIFY" => Ok(0x22),
            "ONMOUSEMOVE" => Ok(0x23),
            "ONMOUSEOUT" => Ok(0x24),
            "ONLBTNDOWN" => Ok(0x25),
            "ONLBTNUP" => Ok(0x26),
            "ONRBTNDOWN" => Ok(0x27),
            "ONRBTNUP" => Ok(0x28),
            "ONWHEELDOWN" => Ok(0x29),
            "ONWHEELUP" => Ok(0x2a),
            "BRIGHTNESS" => Ok(0x2b),
            "ONPLAYEND" => Ok(0x2c),
            "INDEX" => Ok(0x2d),
            "COUNT" => Ok(0x2e),
            "ONLINK" => Ok(0x2f),
            "VISIBLE" => Ok(0x30),
            "COLCOUNT" => Ok(0x31),
            "ROWCOUNT" => Ok(0x32),
            "TEXT" => Ok(0x33),
            "MARGINX" => Ok(0x34),
            "MARGINY" => Ok(0x35),
            "HALIGN" => Ok(0x36),
            "BORDERSOURCETL" => Ok(0x37),
            "BORDERSOURCETC" => Ok(0x38),
            "BORDERSOURCETR" => Ok(0x39),
            "BORDERSOURCECL" => Ok(0x3a),
            "BORDERSOURCECC" => Ok(0x3b),
            "BORDERSOURCECR" => Ok(0x3c),
            "BORDERSOURCEBL" => Ok(0x3d),
            "BORDERSOURCEBC" => Ok(0x3e),
            "BORDERSOURCEBR" => Ok(0x3f),
            "BORDERHALIGNT" => Ok(0x40),
            "BORDERHALIGNC" => Ok(0x41),
            "BORDERHALIGNB" => Ok(0x42),
            "BORDERVALIGNL" => Ok(0x43),
            "BORDERVALIGNC" => Ok(0x44),
            "BORDERVALIGNR" => Ok(0x45),
            "SCROLLSOURCE" => Ok(0x46),
            "CHECKSOURCE" => Ok(0x47),
            "AUTOSCRAP" => Ok(0x48),
            "ONSELECT" => Ok(0x49),
            "RCLICKSCRAP" => Ok(0x4a),
            "ONOPENING" => Ok(0x4b),
            "ONOPENED" => Ok(0x4c),
            "ONCLOSING" => Ok(0x4d),
            "ONCLOSED" => Ok(0x4e),
            "CARETX" => Ok(0x4f),
            "CARETY" => Ok(0x50),
            "IGNOREMOUSE" => Ok(0x51),
            "TEXTPAUSED" => Ok(0x52),
            "TEXTDELAY" => Ok(0x53),
            "HOVERSOURCE" => Ok(0x54),
            "PRESSEDSOURCE" => Ok(0x55),
            "GROUPINDEX" => Ok(0x56),
            "ALLOWALLUP" => Ok(0x57),
            "SELECTED" => Ok(0x58),
            "CAPTUREMASK" => Ok(0x59),
            "POWER" => Ok(0x5a),
            "ORIGWIDTH" => Ok(0x5b),
            "ORIGHEIGHT" => Ok(0x5c),
            "APPEARX" => Ok(0x5d),
            "APPEARY" => Ok(0x5e),
            "PARTMOTION" => Ok(0x5f),
            "PARAM" => Ok(0x60),
            "PARAM2" => Ok(0x61),
            "TOPINDEX" => Ok(0x62),
            "READONLY" => Ok(0x63),
            "CURSOR" => Ok(0x64),
            "POSZOOMED" => Ok(0x65),
            "ONPLAYSTART" => Ok(0x66),
            "PARAM3" => Ok(0x67),
            "ONMOUSEIN" => Ok(0x68),
            "ONMAPIN" => Ok(0x69),
            "ONMAPOUT" => Ok(0x6a),
            "MAPSOURCE" => Ok(0x6b),
            "AMP" => Ok(0x6c),
            "WAVELEN" => Ok(0x6d),
            "SCROLLX" => Ok(0x6e),
            "SCROLLY" => Ok(0x6f),
            "FLIPH" => Ok(0x70),
            "FLIPV" => Ok(0x71),
            "ONIDLE" => Ok(0x72),
            "DISTANCEX" => Ok(0x73),
            "DISTANCEY" => Ok(0x74),
            "CLIPLEFT" => Ok(0x75),
            "CLIPTOP" => Ok(0x76),
            "CLIPWIDTH" => Ok(0x77),
            "CLIPHEIGHT" => Ok(0x78),
            "DURATION" => Ok(0x79),
            "THUMBSOURCE" => Ok(0x7a),
            "BUTTONSOURCE" => Ok(0x7b),
            "MIN" => Ok(0x7c),
            "MAX" => Ok(0x7d),
            "VALUE" => Ok(0x7e),
            "ORIENTATION" => Ok(0x7f),
            "SMALLCHANGE" => Ok(0x80),
            "LARGECHANGE" => Ok(0x81),
            "MAPTEXT" => Ok(0x82),
            "GLYPHWIDTH" => Ok(0x83),
            "GLYPHHEIGHT" => Ok(0x84),
            "ZOOMY" => Ok(0x85),
            "CLICKEDSOURCE" => Ok(0x86),
            "ANIPAUSED" => Ok(0x87),
            "ONHOLD" => Ok(0x88),
            "ONRELEASE" => Ok(0x89),
            "REVERSE" => Ok(0x8a),
            "PLAYING" => Ok(0x8b),
            "REWINDONLOAD" => Ok(0x8c),
            "COMPOTYPE" => Ok(0x8d),
            "FONTSHADOWCOLOR" => Ok(0x8e),
            "FONTBORDER" => Ok(0x8f),
            "FONTSHADOW" => Ok(0x90),
            "ONKEYDOWN" => Ok(0x91),
            "ONKEYUP" => Ok(0x92),
            "ONKEYREPEAT" => Ok(0x93),
            "HANDLEKEY" => Ok(0x94),
            "ONFOCUSIN" => Ok(0x95),
            "ONFOCUSOUT" => Ok(0x96),
            "OVERLAY" => Ok(0x97),
            "TAG" => Ok(0x98),
            "CAPTURELINK" => Ok(0x99),
            "FONTHOVERBORDER" => Ok(0x9a),
            "FONTHOVERBORDERCOLOR" => Ok(0x9b),
            "FONTHOVERSHADOW" => Ok(0x9c),
            "FONTHOVERSHADOWCOLOR" => Ok(0x9d),
            "BARSIZE" => Ok(0x9e),
            "MUTEONLOAD" => Ok(0x9f),
            "PLUSX" => Ok(0xa0),
            "PLUSY" => Ok(0xa1),
            "CARETHEIGHT" => Ok(0xa2),
            "REPEATPOS" => Ok(0xa3),
            "BLURSPAN" => Ok(0xa4),
            "BLURDELAY" => Ok(0xa5),
            "FONTCHANGEABLED" => Ok(0xa6),
            "IMEMODE" => Ok(0xa7),
            "FLOATANGLE" => Ok(0xa8),
            "FLOATZOOMX" => Ok(0xa9),
            "FLOATZOOMY" => Ok(0xaa),
            "CAPMASKLEVEL" => Ok(0xab),
            "PADDINGLEFT" => Ok(0xac),
            "PADDINGRIGHT" | "PADDING_RIGHT" => Ok(0xad),
            _ => Err(fail(format!("unsupported scene property {name:?}"))),
        };
    }
    // The command flags encode one-based fields. Compiled GetProp/SetProp
    // arguments address the same fields with zero-based indices.
    usize::try_from(value.integer()?)
        .map(|index| index + 1)
        .map_err(|_| fail("invalid scene property index"))
}

fn compo_matches_type(kind: ObjectKind, filter: i32) -> bool {
    match filter {
        0 => true,
        1 => kind == ObjectKind::Message,
        2 => kind == ObjectKind::Box,
        3 => kind == ObjectKind::Timer,
        4 => kind == ObjectKind::Movie,
        5 => kind == ObjectKind::Particle,
        6 => kind == ObjectKind::Fire,
        7 => kind == ObjectKind::Tile,
        8 => kind == ObjectKind::Image,
        9 => kind == ObjectKind::Caption,
        10 => kind == ObjectKind::CgCaption,
        11 => kind == ObjectKind::Menu,
        12 => kind == ObjectKind::Menu,
        13 => kind == ObjectKind::Memo,
        14 => kind == ObjectKind::Button,
        15 => kind == ObjectKind::Edit,
        16 => matches!(kind, ObjectKind::Movie | ObjectKind::Sound),
        17 => kind == ObjectKind::Sound,
        18 => kind == ObjectKind::Slider,
        19 => kind == ObjectKind::Scrollbar,
        20 => kind == ObjectKind::Gauge,
        21 => kind == ObjectKind::MapImg,
        22 => kind == ObjectKind::Wave,
        23 => kind == ObjectKind::Motion,
        _ => false,
    }
}

fn has_ancestor(objects: &HashMap<String, Object>, name: &str, ancestor: &str) -> bool {
    let mut current = name;
    for _ in 0..16 {
        let Some(object) = objects.get(current) else {
            return false;
        };
        let parent = object.parent();
        if parent.is_empty() {
            return false;
        }
        if parent == ancestor {
            return true;
        }
        current = parent;
    }
    false
}

fn is_literal_true(condition: &Expression) -> bool {
    matches!(
        condition.0.as_slice(),
        [expression::Operation {
            opcode: 1,
            function: None,
            args,
            ..
        }] if matches!(
            args.as_slice(),
            [expression::Operand::Literal(Value::Flag(true) | Value::Int(1))]
        )
    )
}

fn is_clickable_kind(kind: ObjectKind) -> bool {
    !matches!(
        kind,
        ObjectKind::Menu
            | ObjectKind::Timer
            | ObjectKind::Motion
            | ObjectKind::Sound
            | ObjectKind::Movie
            | ObjectKind::Particle
            | ObjectKind::Fire
            | ObjectKind::Wave
            | ObjectKind::Message
            | ObjectKind::Memo
            | ObjectKind::CgCaption
            | ObjectKind::Edit
            | ObjectKind::Cabinet
            | ObjectKind::Slider
            | ObjectKind::Scrollbar
            | ObjectKind::Gauge
    )
}

fn clickable_callback(object: &Object) -> Option<String> {
    for prop in [TIMER_CALLBACK, ON_LBTN_UP, ON_LBTN_DOWN] {
        if let Ok(callback) = property_string(&object.properties, prop) {
            if !callback.is_empty() {
                return Some(callback);
            }
        }
    }
    None
}

fn timer_delay(timer: &Object) -> u64 {
    let delay = timer.number(TIMER_DELAY, 0);
    if delay <= 0 {
        TIMER_QUANTUM_MS
    } else {
        delay as u64
    }
}

fn object_value(
    objects: &HashMap<String, Object>,
    audio: &Audio,
    images: &HashMap<String, (i32, i32)>,
    name: &str,
    index: usize,
    text: &str,
) -> Value {
    let Some(object) = objects.get(name) else {
        return Value::Empty;
    };
    match index {
        1 => Value::Str(name.to_owned()),
        0x33 if object.kind == ObjectKind::Message => Value::Str(if !object.message_text.is_empty() {
            object.message_text.clone()
        } else {
            text.to_owned()
        }),
        0x5b | 0x5c => {
            if let Some(existing) = object.properties.get(&index) {
                return existing.clone();
            }
            if let Ok(src) = property_string(&object.properties, 3) {
                if let Ok(canon) = key(&src) {
                    if let Some(&(w, h)) = images.get(&canon) {
                        return Value::Int(if index == 0x5b { w } else { h });
                    }
                }
            }
            object
                .properties
                .get(&(if index == 0x5b { 6 } else { 7 }))
                .cloned()
                .unwrap_or_default()
        }
        0x8d => object
            .properties
            .get(&index)
            .cloned()
            .unwrap_or_else(|| Value::Int(object_kind_type_id(object.kind))),
        PLAYING if object.kind == ObjectKind::Sound => Value::Flag(audio.is_playing(name)),
        PLAYING if object.kind == ObjectKind::Movie => {
            Value::Flag(object.number(PLAYING, 0) != 0 && object.number(PAUSED, 0) == 0)
        }
        _ => object.properties.get(&index).cloned().unwrap_or_default(),
    }
}

fn object_position(objects: &HashMap<String, Object>, name: &str, depth: usize) -> (i32, i32) {
    let Some(object) = objects.get(name).filter(|_| depth < 16) else {
        return (0, 0);
    };
    let (left, top) = match object.properties.get(&2) {
        Some(Value::Str(parent)) => object_position(objects, parent, depth + 1),
        _ => (0, 0),
    };
    (
        left.saturating_add(object.number(4, 0))
            .saturating_add(object.number(0xa0, 0)),
        top.saturating_add(object.number(5, 0))
            .saturating_add(object.number(0xa1, 0)),
    )
}

fn component_root<'a>(objects: &'a HashMap<String, Object>, mut name: &'a str) -> Option<&'a str> {
    for _ in 0..16 {
        let parent = objects.get(name)?.parent();
        if parent.is_empty() {
            return Some(name);
        }
        name = parent;
    }
    None
}

fn on_primary<'a>(objects: &'a HashMap<String, Object>, mut name: &'a str) -> bool {
    for _ in 0..16 {
        let Some(object) = objects.get(name) else {
            return false;
        };
        if object.kind == ObjectKind::Cabinet {
            return false;
        }
        match object.parent() {
            "" => return true,
            "\x01" => return false,
            parent => name = parent,
        }
    }
    false
}

fn in_cabinet<'a>(objects: &'a HashMap<String, Object>, mut name: &'a str) -> bool {
    for _ in 0..16 {
        let Some(object) = objects.get(name) else {
            return false;
        };
        if object.kind == ObjectKind::Cabinet {
            return true;
        }
        name = object.parent();
        if name.is_empty() || name == "\x01" {
            return false;
        }
    }
    false
}

fn visible_on_primary<'a>(objects: &'a HashMap<String, Object>, name: &'a str) -> bool {
    visible_on_buffer(objects, name, false)
}

fn visible_on_buffer<'a>(
    objects: &'a HashMap<String, Object>,
    mut name: &'a str,
    on_back: bool,
) -> bool {
    let wanted = if on_back { "\x01" } else { "" };
    let rejected = if on_back { "" } else { "\x01" };
    for _ in 0..16 {
        let Some(object) = objects.get(name) else {
            return false;
        };
        if object.kind == ObjectKind::Cabinet
            || object.number(0x30, 1) == 0
            || object.number(0x0c, 255) == 0
        {
            return false;
        }
        let parent = object.parent();
        if parent == wanted {
            return true;
        }
        if parent == rejected {
            return false;
        }
        name = parent;
    }
    false
}

fn menu_choice_index(menu: &MenuInput, choice: &Value) -> Option<usize> {
    match choice {
        Value::Str(name) => menu.choices.iter().position(|choice| choice == name),
        _ => choice
            .integer()
            .ok()
            .map(|index| index as usize)
            .filter(|index| *index < menu.choices.len()),
    }
}

fn instruction_error(path: &str, instruction: &Instruction, error: ScriptError) -> ScriptError {
    fail(format!(
        "{path}:{} opcode {:#04x}: {error}",
        instruction.line, instruction.opcode
    ))
}

fn property_string(
    properties: &BTreeMap<usize, Value>,
    index: usize,
) -> Result<String, ScriptError> {
    Ok(properties
        .get(&index)
        .map(Value::string)
        .transpose()?
        .unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use expression::{Operand, Operation};
    use serde_json::json;

    fn literal(value: Value) -> Expression {
        Expression(vec![Operation {
            opcode: 1,
            destination: String::new(),
            function: None,
            args: vec![Operand::Literal(value)],
        }])
    }

    fn string(value: &str) -> Expression {
        literal(Value::Str(value.into()))
    }

    fn number(value: i32) -> Expression {
        literal(Value::Int(value))
    }

    fn function(opcode: u8, args: Vec<Value>) -> Expression {
        Expression(vec![Operation {
            opcode: 0x0b,
            destination: String::new(),
            function: Some(opcode),
            args: args.into_iter().map(Operand::Literal).collect(),
        }])
    }

    fn wait_for(condition: Expression, duration: i32) -> Command {
        Command::Wait {
            condition,
            time: number(duration),
            stop_event: number(0),
        }
    }

    fn compiled(commands: Vec<Command>) -> Program {
        Program {
            version: 117,
            flags: 0,
            labels: HashMap::new(),
            warnings: Vec::new(),
            instructions: commands
                .into_iter()
                .enumerate()
                .map(|(line, command)| Instruction {
                    opcode: 0,
                    line: line as u32,
                    indent: 0,
                    muted: false,
                    not_update: false,
                    command,
                })
                .collect(),
        }
    }

    #[test]
    fn polling_wait_loops_surface_visible_buttons_as_host_choices() {
        // A minigame polls a variable that its OnClick callback writes while it
        // keeps re-running the same timed Wait. Before this, the loop could never
        // receive the click and the instruction budget aborted the scene.
        let mut vm = Vm::new("start.lsb").unwrap();
        let callback = compiled(vec![Command::Calc(Expression(vec![Operation {
            opcode: 1,
            destination: "clicked".into(),
            function: None,
            args: vec![Operand::Literal(Value::Int(1))],
        }]))]);
        let main = compiled(vec![
            Command::Declare {
                name: "clicked".into(),
                kind: 1,
                initial: number(0),
                scope: 1,
            },
            Command::Image(BTreeMap::from([
                (1, string("LUK")),
                (3, string("graphics/luk.gal")),
                (TIMER_CALLBACK, string("cb.lsb:0")),
            ])),
            Command::Label("loop".into()),
            wait_for(number(1), 5),
            Command::Jump(
                Target {
                    path: String::new(),
                    line: 2,
                },
                Expression(vec![Operation {
                    opcode: 0x0b,
                    destination: String::new(),
                    function: Some(0x0e),
                    args: vec![
                        Operand::Variable("clicked".into()),
                        Operand::Literal(Value::Int(1)),
                    ],
                }]),
            ),
            Command::Terminate,
        ]);
        vm.scripts.insert("start.lsb".into(), Script::Loaded(Arc::new(main)));
        vm.scripts.insert("cb.lsb".into(), Script::Loaded(Arc::new(callback)));

        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.choices, ["LUK"]);
        assert!(!scene.timed_frames.is_empty());
        assert!(!scene.finished);

        let scene = vm.advance(Some(0)).unwrap();
        assert!(scene.choices.is_empty());
        assert!(scene.finished);
    }

    #[test]
    fn each_message_box_keeps_its_own_page_and_timed_layout() {
        let text = |target, words| Command::Text {
            text: words,
            target: string(target),
            history: number(0),
            wait: number(0),
            stop_event: number(0),
        };
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.set_screen_size(640, 480).unwrap();
        let commands = [
            Command::Box(BTreeMap::from([
                (1, string("panel")),
                (4, number(80)),
                (5, number(285)),
                (6, number(540)),
                (7, number(150)),
            ])),
            Command::MessageBox(BTreeMap::from([
                (1, string("name")),
                (2, string("panel")),
                (4, number(14)),
                (5, number(9)),
                (6, number(120)),
                (7, number(30)),
                (TEXT, string("Narrator")),
            ])),
            Command::MessageBox(BTreeMap::from([
                (1, string("dialogue")),
                (2, string("panel")),
                (4, number(14)),
                (5, number(42)),
                (0x0d, number(1)),
                (FONT_HEIGHT, number(18)),
                (FONT_COLOR, number(0xa75921)),
                (MARGIN_X, number(4)),
                (MARGIN_Y, number(6)),
                (H_ALIGN, number(1)),
                (PADDING_LEFT, number(3)),
            ])),
            text(
                "dialogue",
                vec![
                    Word::Text("First page".into()),
                    Word::Page,
                    Word::Text("Second page".into()),
                ],
            ),
            wait_for(number(1), 100),
            Command::ClearText(string("dialogue")),
            wait_for(number(1), 100),
            Command::SetProperty {
                name: string("panel"),
                property: string("VISIBLE"),
                value: number(0),
            },
            wait_for(number(1), 0),
            Command::DeleteObject(string("panel")),
            Command::Terminate,
        ];
        vm.scripts.insert(
            "start.lsb".into(),
            Script::Loaded(Arc::new(Program {
                version: 117,
                flags: 0,
                labels: HashMap::new(),
                warnings: Vec::new(),
                instructions: commands
                    .into_iter()
                    .enumerate()
                    .map(|(line, command)| Instruction {
                        opcode: 0,
                        line: line as u32,
                        indent: 0,
                        muted: false,
                        not_update: false,
                        command,
                    })
                    .collect(),
            })),
        );
        let scene = vm.advance(None).unwrap();
        let messages = scene.message_layers.as_deref().unwrap();
        assert_eq!(scene.text, "First page");
        assert_eq!(messages[0].text, "Narrator");
        assert_eq!(messages[1].text, "First page");
        let dialogue = &messages[1];
        assert_eq!(
            (dialogue.x, dialogue.y, dialogue.width, dialogue.height),
            (94, 327, 526, 108)
        );
        assert_eq!(dialogue.style.color, "#2159A7");
        assert_eq!(dialogue.style.align, "center");
        assert_eq!(dialogue.style.margin_left, 7);
        assert_eq!(dialogue.style.margin_right, 4);

        let scene = vm.advance(None).unwrap();
        let first = scene.timed_frames[0].message_layers.as_deref().unwrap();
        let second = scene.timed_frames[1].message_layers.as_deref().unwrap();
        assert_eq!(first[0].text, "Narrator");
        assert_eq!(first[1].text, "Second page");
        assert_eq!(second[0].text, "Narrator");
        assert_eq!(second[1].text, "");
        assert!(first.iter().all(|layer| layer.visible));
        assert!(scene.text.is_empty());
        assert!(scene
            .message_layers
            .as_deref()
            .unwrap()
            .iter()
            .all(|layer| !layer.visible));

        let scene = vm.advance(None).unwrap();
        assert!(scene.finished);
        assert_eq!(
            serde_json::to_value(scene).unwrap()["message_layers"],
            json!([])
        );
    }

    fn audio_program() -> Vm {
        let sound = |channel, source, paused, repeat| {
            Command::Sound(BTreeMap::from([
                (1, string(channel)),
                (3, string(source)),
                (PAUSED, number(paused)),
                (VOLUME, number(920)),
                (REPEAT, number(repeat)),
            ]))
        };
        let playing = || {
            Expression(vec![Operation {
                opcode: 0,
                destination: String::new(),
                function: Some(0x02),
                args: vec![
                    Operand::Literal(Value::Str("click".into())),
                    Operand::Literal(Value::Int((PLAYING - 1) as i32)),
                ],
            }])
        };
        let commands = [
            sound("music", "sound/loop.ogg", 0, 1),
            sound("click", "sound/menu.wav", 1, 0),
            wait_for(number(1), 0),
            Command::MediaPlay(string("click")),
            wait_for(playing(), 0),
            Command::MediaPlay(string("click")),
            wait_for(playing(), 0),
            Command::DeleteObject(string("click")),
            Command::SetProperty {
                name: string("music"),
                property: number((VOLUME - 1) as i32),
                value: number(500),
            },
            wait_for(number(1), 25),
            Command::SetProperty {
                name: string("music"),
                property: string("PR_REPEAT"),
                value: number(0),
            },
            wait_for(number(1), 50),
            Command::MovieStop {
                target: string("music"),
                time: number(300),
                wait: number(1),
                stop_event: number(0),
            },
            wait_for(number(1), 0),
        ];
        let program = Program {
            version: 117,
            flags: 0,
            instructions: commands
                .into_iter()
                .enumerate()
                .map(|(line, command)| Instruction {
                    opcode: 0,
                    indent: 0,
                    muted: false,
                    not_update: false,
                    line: line as u32,
                    command,
                })
                .collect(),
            labels: HashMap::new(),
            warnings: Vec::new(),
        };
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.scripts
            .insert("start.lsb".into(), Script::Loaded(Arc::new(program)));
        vm
    }

    #[test]
    fn audio_events_repeat_at_script_positions_and_replay_deterministically() {
        let mut vm = audio_program();
        let initial = serde_json::to_value(vm.advance(None).unwrap()).unwrap();
        assert_eq!(
            initial["audio_events"],
            json!([{
                "op": "play", "sequence": 1, "id": 1, "channel": "music",
                "source": "sound/loop.ogg", "volume": 92, "repeat": true
            }])
        );
        assert_eq!(initial["audio"][0]["id"], 1);

        let scene = serde_json::to_value(vm.advance(None).unwrap()).unwrap();
        let frames = scene["timed_frames"].as_array().unwrap();
        assert_eq!(frames.len(), 5);
        for (index, id) in [2, 3].into_iter().enumerate() {
            let frame = &frames[index];
            assert_eq!(frame["duration_ms"], 0);
            assert_eq!(frame["wait_audio"], json!([id]));
            assert_eq!(frame["audio"][0]["id"], 1);
            assert_eq!(frame["audio_events"][0]["source"], "sound/menu.wav");
            assert_eq!(frame["audio_events"][0]["id"], id);
        }
        assert_eq!(frames[2]["duration_ms"], 25);
        assert_eq!(frames[2]["audio"][0]["volume"], 50);
        assert_eq!(
            frames[2]["audio_events"],
            json!([{"op": "volume", "sequence": 4, "channel": "music", "volume": 50}])
        );
        assert_eq!(frames[3]["duration_ms"], 50);
        assert!(frames[3].get("audio").is_none());
        assert_eq!(
            frames[3]["audio_events"],
            json!([{"op": "repeat", "sequence": 5, "channel": "music", "repeat": false}])
        );
        assert_eq!(frames[4]["duration_ms"], 300);
        assert_eq!(
            frames[4]["audio_events"],
            json!([{"op": "stop", "sequence": 6, "channel": "music", "fade_ms": 300}])
        );
        assert_eq!(scene["audio_sequence"], 6);
        assert!(scene.get("audio_events").is_none());

        let mut replay = audio_program();
        replay.advance(None).unwrap();
        assert_eq!(
            serde_json::to_value(replay.advance(None).unwrap()).unwrap(),
            scene
        );
    }

    #[test]
    fn ordinary_menu_passes_selected_text_and_original_row_to_its_handler() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let callback = "selected.lsb".to_owned();
        let program = Program {
            version: 117,
            flags: 0,
            instructions: Vec::new(),
            labels: HashMap::new(),
            warnings: Vec::new(),
        };
        vm.scripts
            .insert(callback.clone(), Script::Loaded(Arc::new(program)));
        let name = "route".to_owned();
        vm.insert_object(name.clone(), ObjectKind::Menu, BTreeMap::new())
            .unwrap();
        vm.menus.insert(
            name,
            MenuInput {
                callback,
                auto_scrap: false,
                choices: ["Hidden", "Leave", "Browse"].map(String::from).to_vec(),
                hidden: vec![true, false, false],
                disabled: vec![false; 3],
                checked: vec![false; 3],
                selected: vec![false; 3],
                preview: None,
                click: String::new(),
            },
        );
        assert!(vm.present_menu());
        vm.choose(1).unwrap();
        assert_eq!(vm.variables.read("@ParamCount").unwrap(), Value::Int(2));
        assert_eq!(
            vm.variables.read("@ParamStr[0]").unwrap(),
            Value::Str("Browse".into())
        );
        assert_eq!(vm.variables.read("@ParamStr[1]").unwrap(), Value::Int(2));
    }

    #[test]
    fn menu_functions_use_named_objects_and_keep_compiled_indices() {
        let mut vm = Vm::new("start.lsb").unwrap();
        for (name, rows) in [
            ("toolbar", "Settings\nSave"),
            ("route", "Home\nPier\nBeach"),
        ] {
            vm.open_menu(
                &BTreeMap::from([
                    (1, string(name)),
                    (0x33, string(rows)),
                    (0x49, string("selected.lsb")),
                ]),
                false,
            )
            .unwrap();
        }
        let row = |menu: &str, index| vec![Value::Str(menu.into()), Value::Int(index)];
        for (opcode, index) in [(0x84, 0), (0x8d, 1)] {
            let mut args = row("route", index);
            args.push(Value::Flag(false));
            vm.eval(&function(opcode, args)).unwrap();
        }
        assert!(vm.present_menu());
        assert_eq!(vm.scene.choices, ["Beach"]);
        let layout = vm.scene.choice_menu.as_ref().unwrap();
        assert_eq!(layout.rows.len(), 2);
        assert_eq!(layout.rows[0].text, "Home");
        assert_eq!(layout.rows[0].index, None);
        assert_eq!(layout.rows[1].text, "Beach");
        assert_eq!(layout.rows[1].index, Some(0));
        for (menu, index, expected) in [
            ("toolbar", 0, "Settings"),
            ("route", 0, "Home"),
            ("route", 1, "Pier"),
            ("route", -1, ""),
            ("missing", 0, ""),
        ] {
            assert_eq!(
                vm.eval(&function(0xa3, row(menu, index))).unwrap(),
                Value::Str(expected.into())
            );
        }
    }

    #[test]
    fn multi_frame_images_carry_frame_metadata_and_skip_background_promotion() {
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.insert_image_frames("anim.gal", 3).unwrap();
        let mut props = BTreeMap::new();
        props.insert(1, string("anim"));
        props.insert(3, string("anim.gal"));
        props.insert(4, number(0));
        props.insert(5, number(0));
        props.insert(6, number(8));
        props.insert(7, number(8));
        props.insert(PR_INDEX, number(1));
        vm.make_object(ObjectKind::Image, &props).unwrap();
        vm.update_background();
        assert_eq!(vm.scene.background, None);
        assert_eq!(
            serde_json::to_value(&vm.scene.image_layers).unwrap(),
            json!([{"source": "anim.gal", "left": 0, "top": 0, "frame": 1, "frames": 3}])
        );

        let mut props = BTreeMap::new();
        props.insert(1, string("clamped"));
        props.insert(3, string("anim.gal"));
        props.insert(6, number(8));
        props.insert(7, number(8));
        props.insert(PR_INDEX, number(9));
        vm.make_object(ObjectKind::Image, &props).unwrap();
        vm.update_background();
        assert_eq!(
            serde_json::to_value(&vm.scene.image_layers).unwrap(),
            json!([
                {"source": "anim.gal", "left": 0, "top": 0, "frame": 1, "frames": 3},
                {"source": "anim.gal", "left": 0, "top": 0, "frame": 2, "frames": 3}
            ])
        );
    }

    #[test]
    fn static_images_omit_frame_metadata_and_still_become_the_background() {
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.insert_image_frames("still.gal", 1).unwrap();
        let mut props = BTreeMap::new();
        props.insert(1, string("still"));
        props.insert(3, string("still.gal"));
        props.insert(6, number(8));
        props.insert(7, number(8));
        vm.make_object(ObjectKind::Image, &props).unwrap();
        vm.update_background();
        assert_eq!(vm.scene.background.as_deref(), Some("still.gal"));
        assert!(vm.scene.image_layers.is_empty());
    }

    #[test]
    fn timed_flip_preserves_artwork_before_it_is_removed() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let mut execute = |command| {
            vm.execute(&Instruction {
                opcode: 0,
                indent: 0,
                muted: false,
                not_update: false,
                line: 0,
                command,
            })
            .unwrap();
        };
        execute(Command::Image(BTreeMap::from([
            (1, string("card")),
            (2, string("\x01")),
            (3, string("card.gal")),
            (4, number(45)),
            (5, number(54)),
        ])));
        execute(Command::Flip {
            wipe: number(1),
            time: number(700),
            reverse: number(0),
            act: number(0),
            targets: Vec::new(),
            delete: number(0),
            params: [number(0), number(0)],
            source: string(""),
            stop_event: number(1),
            difference_only: number(1),
        });
        execute(Command::DeleteObject(string("card")));

        assert!(vm.scene.image_layers.is_empty());
        let frames = vm.scene.timed_frames.as_slice();
        assert_eq!(frames.len(), 14);
        assert_eq!(
            frames.iter().map(|frame| frame.duration_ms).sum::<u32>(),
            700
        );
        let first = serde_json::to_value(&frames[0].image_layers).unwrap();
        assert_eq!(
            first,
            json!([{"source": "card.gal", "left": 45, "top": 54, "opacity": 0}])
        );
        let last = serde_json::to_value(&frames[13].image_layers).unwrap();
        assert_eq!(last, json!([{"source": "card.gal", "left": 45, "top": 54}]));
    }

    #[test]
    fn event_wait_advances_timers_and_resolves_property_motion() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let add_program = |vm: &mut Vm, path: &str, commands: Vec<Command>| {
            let instructions = commands
                .into_iter()
                .enumerate()
                .map(|(line, command)| Instruction {
                    opcode: 0,
                    indent: 0,
                    muted: false,
                    not_update: false,
                    line: line as u32,
                    command,
                })
                .collect();
            vm.scripts.insert(
                path.into(),
                Script::Loaded(Arc::new(Program {
                    version: 117,
                    flags: 0,
                    instructions,
                    labels: HashMap::new(),
                    warnings: Vec::new(),
                })),
            );
        };
        add_program(
            &mut vm,
            "start.lsb",
            vec![
                Command::Box(BTreeMap::from([
                    (1, string("panel")),
                    (6, number(100)),
                    (7, number(50)),
                    (9, string("$332211")),
                    (0x0c, number(120)),
                ])),
                Command::Timer(BTreeMap::from([
                    (1, string("timer")),
                    (TIMER_DELAY, number(30)),
                    (TIMER_CALLBACK, string("callback.lsb")),
                ])),
                wait_for(function(0x13, vec![Value::Str("timer".into())]), 0),
                wait_for(number(1), 0),
            ],
        );
        add_program(
            &mut vm,
            "callback.lsb",
            vec![
                Command::PropertyMotion {
                    name: string("move"),
                    target: string("panel"),
                    property: number(3),
                    value: number(50),
                    time: number(10),
                    move_type: number(0),
                    paused: number(0),
                },
                wait_for(function(0x13, vec![Value::Str("move".into())]), 0),
                Command::DeleteObject(string("timer")),
            ],
        );
        let scene = vm.advance(None).unwrap();
        assert_eq!(
            scene
                .timed_frames
                .iter()
                .map(|frame| frame.duration_ms)
                .sum::<u32>(),
            40
        );
        assert_eq!(
            serde_json::to_value(&scene.image_layers).unwrap(),
            json!([
                {"fill_rgb": 0x112233, "width": 100, "height": 50, "left": 50, "top": 0, "opacity": 120}
            ])
        );
        assert_eq!(vm.variables.read("@TickCount").unwrap(), Value::Int(40));
    }

    fn program_vm(commands: Vec<Command>) -> Vm {
        let instructions = commands
            .into_iter()
            .enumerate()
            .map(|(line, command)| Instruction {
                opcode: 0,
                line: line as u32,
                indent: 0,
                muted: false,
                not_update: false,
                command,
            })
            .collect();
        let mut vm = Vm::new("start.lsb").unwrap();
        vm.set_screen_size(640, 480).unwrap();
        vm.scripts.insert(
            "start.lsb".into(),
            Script::Loaded(Arc::new(Program {
                version: 117,
                flags: 0,
                instructions,
                labels: HashMap::new(),
                warnings: Vec::new(),
            })),
        );
        vm
    }

    #[test]
    fn silent_wait_polling_loops_yield_scenes_instead_of_hitting_the_limit() {
        let mut vm = program_vm(vec![
            wait_for(literal(Value::Flag(true)), 1),
            Command::Jump(
                Target {
                    path: String::new(),
                    line: 0,
                },
                literal(Value::Flag(true)),
            ),
        ]);
        // The idle loop returns a scene for host input instead of spinning to
        // the instruction limit.
        assert!(!vm.advance(None).unwrap().finished);
        // The next tap is surfaced through the input flags and also resumes.
        assert!(!vm.advance(None).unwrap().finished);
        assert!(matches!(
            vm.variables.read("@KeyPush").unwrap(),
            Value::Array(values) if values.is_empty()
        ));
    }

    fn text_command(words: Vec<Word>) -> Command {
        Command::Text {
            text: words,
            target: string("box"),
            history: number(0),
            wait: number(0),
            stop_event: number(0),
        }
    }

    fn instruction(command: Command) -> Instruction {
        Instruction {
            opcode: 0,
            line: 0,
            indent: 0,
            muted: false,
            not_update: false,
            command,
        }
    }

    #[test]
    fn reset_commands_jump_to_the_target_page() {
        let target = || Target {
            path: String::new(),
            line: 3,
        };
        let mut vm = program_vm(vec![
            Command::Box(BTreeMap::from([
                (1, string("panel")),
                (6, number(100)),
                (7, number(50)),
                (9, number(0xff00)),
            ])),
            Command::Reset {
                target: target(),
                all_clear: false,
                full: false,
            },
            text_command(vec![Word::Text("skipped".into())]),
            Command::Label("after".into()),
            text_command(vec![Word::Text("reached".into())]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "reached");
        assert!(vm.objects.contains_key("panel"), "PCReset keeps components");

        // A full Reset starts from the label but drops every component and variable.
        let mut vm = program_vm(vec![
            Command::Label("start".into()),
            Command::Terminate,
            Command::Label("target".into()),
        ]);
        vm.variables.assign("hp".into(), Value::Int(5)).unwrap();
        vm.execute(&instruction(Command::Box(BTreeMap::from([
            (1, string("panel")),
            (6, number(10)),
            (7, number(10)),
            (9, number(0xff00)),
        ]))))
        .unwrap();
        assert!(vm.objects.contains_key("panel"));
        vm.execute(&instruction(Command::Reset {
            target: Target {
                path: String::new(),
                line: 2,
            },
            all_clear: true,
            full: true,
        }))
        .unwrap();
        assert!(vm.objects.is_empty());
        // `read` degrades an undeclared name to Empty (with a warning) instead of
        // failing, so a reset variable looks exactly like one that never existed.
        assert_eq!(vm.variables.read("hp").unwrap(), Value::Empty);
        assert!(vm
            .variables
            .take_pending()
            .iter()
            .any(|warning| warning.contains("\"hp\"")));
        assert_eq!(vm.variables.read("@ScrWidth").unwrap(), Value::Int(640));
        assert_eq!(vm.frame.pc, 2);
    }

    #[test]
    fn warnings_are_deduplicated_and_attached_to_scenes() {
        let mut vm = program_vm(vec![
            Command::Ignored("warning one"),
            Command::Ignored("warning two"),
            Command::Ignored("warning one"),
            text_command(vec![Word::Text("done".into())]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "done");
        assert_eq!(scene.warnings, ["warning one", "warning two"]);
        assert!(scene.finished);
    }

    #[test]
    fn reading_an_undeclared_variable_warns_without_aborting_the_scene() {
        // Localized scripts reference stat names the original engine never
        // initialised (for example the battle script's 守備); LiveMaker reads
        // those as Empty, so the scene must continue with a deduplicated warning.
        let mut vm = program_vm(vec![
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "____d_0".into(),
                function: None,
                args: vec![Operand::Variable("守備".into())],
            }])),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "____d_0".into(),
                function: None,
                args: vec![Operand::Variable("守備".into())],
            }])),
            text_command(vec![Word::Text("done".into())]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "done");
        assert_eq!(
            scene
                .warnings
                .iter()
                .filter(|warning| warning.contains("undefined variable"))
                .count(),
            1
        );
        assert_eq!(vm.variables.read("____d_0").unwrap(), Value::Empty);
    }

    #[test]
    fn tpword_degradation_skips_history_and_unsupported_words() {
        let mut vm = program_vm(vec![
            text_command(vec![
                Word::Text("A".into()),
                Word::Unsupported("inline image"),
                Word::Text("B".into()),
                Word::Div {
                    align: 1,
                    padleft: 2,
                    padright: 0,
                    noheight: 0,
                },
                Word::Indent,
                Word::History("h".into()),
                Word::Text("C".into()),
            ]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "AB C");
        assert!(scene
            .warnings
            .iter()
            .any(|warning| warning.contains("inline image ignored")));
    }

    fn name_database_vm(name_expression: &str, command: impl FnOnce(Vec<Word>) -> Command) -> Vm {
        let source = "画像\t文字列\r\n101test.gal\t海\\n\r\n";
        let (encoded, _, errors) = encoding_rs::SHIFT_JIS.encode(source);
        assert!(!errors);
        let mut vm = program_vm(vec![
            Command::Calc(function(
                0x57,
                vec![Value::Str("DB名前代替".into()), Value::Flag(false)],
            )),
            Command::Calc(function(0x6b, vec![Value::Str("名前.tsv".into())])),
            command(vec![Word::Variable(name_expression.into())]),
            Command::Terminate,
        ]);
        vm.insert_text_resource("名前.tsv", &encoded).unwrap();
        vm
    }

    #[test]
    fn tpword_dynamic_database_names_resolve_into_message_text() {
        let expression =
            "DBDirectGetStr(\"DB名前代替\",\"画像\",\"101test.gal\",FALSE,FALSE,\"文字列\",\"\")";
        let mut vm = name_database_vm(expression, text_command);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "海");
        assert!(scene.warnings.is_empty(), "{:?}", scene.warnings);
        // The history-only variant keeps the speaker out of the main message box
        // and records it into the backlog buffer instead.
        let mut history_vm = program_vm(vec![
            Command::Calc(function(
                0x57,
                vec![Value::Str("DB名前代替".into()), Value::Flag(false)],
            )),
            Command::Calc(function(0x6b, vec![Value::Str("名前.tsv".into())])),
            text_command(vec![Word::History(expression.into()), Word::Text("B".into())]),
            Command::Terminate,
        ]);
        let source = "画像\t文字列\r\n101test.gal\t海\\n\r\n";
        let (encoded, _, errors) = encoding_rs::SHIFT_JIS.encode(source);
        assert!(!errors);
        history_vm.insert_text_resource("名前.tsv", &encoded).unwrap();
        let scene = history_vm.advance(None).unwrap();
        assert_eq!(scene.text, "B");
        assert_eq!(scene.history.len(), 1);
        assert_eq!(scene.history[0].speaker.as_deref(), Some("海"));
        assert_eq!(scene.history[0].text, "B");
        assert!(scene.warnings.is_empty(), "{:?}", scene.warnings);
    }

    #[test]
    fn tpword_name_expressions_handle_arithmetic_and_arrays() {
        let mut vm = program_vm(vec![
            Command::Calc(function(
                0x57,
                vec![Value::Str("DB名前代替".into()), Value::Flag(false)],
            )),
            Command::Calc(function(0x6b, vec![Value::Str("名前.tsv".into())])),
            text_command(vec![
                Word::Text("HP:".into()),
                Word::Variable("DBDirectGetInt(\"DB名前代替\",\"画像\",\"101test.gal\",FALSE,FALSE,\"数値\",-1)".into()),
                Word::Text("/".into()),
                Word::Variable("DBDirectGetInt(\"DB名前代替\",\"画像\",[\"101test.gal\"],FALSE,FALSE,\"数値\",-1) * 2".into()),
                Word::Text("/".into()),
                Word::Variable("HP - 3".into()),
            ]),
            Command::Terminate,
        ]);
        let source = "画像\t文字列\t数値 int\r\n101test.gal\t海\\n\t7\r\n";
        let (encoded, _, errors) = encoding_rs::SHIFT_JIS.encode(source);
        assert!(!errors);
        vm.insert_text_resource("名前.tsv", &encoded).unwrap();
        vm.variables.assign("HP".into(), Value::Int(10)).unwrap();
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "HP:7/14/7");
        assert!(scene.warnings.is_empty(), "{:?}", scene.warnings);
    }

    #[test]
    fn malformed_tpword_name_expressions_fall_back_with_a_warning() {
        let mut vm = program_vm(vec![
            text_command(vec![
                Word::Text("A".into()),
                Word::Variable("DBDirectGetStr(\"閉じない".into()),
                Word::Text("B".into()),
            ]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "AB");
        assert!(scene
            .warnings
            .iter()
            .any(|warning| warning.contains("undefined variable")));
    }

    #[test]
    fn committed_pages_drive_get_history_count() {
        let count = function(0x8e, vec![]);
        let mut vm = program_vm(vec![
            text_command(vec![
                Word::Text("one".into()),
                Word::Page,
                Word::Text("two".into()),
            ]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "one");
        assert_eq!(vm.eval(&count).unwrap(), Value::Int(1));
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "two");
        assert_eq!(vm.eval(&count).unwrap(), Value::Int(2));
    }

    #[test]
    fn setprop_and_menu_check_functions_mirror_command_semantics() {
        let mut vm = program_vm(vec![Command::Terminate]);
        vm.execute(&instruction(Command::Box(BTreeMap::from([
            (1, string("panel")),
            (6, number(100)),
            (7, number(50)),
            (9, number(0xff00)),
        ]))))
        .unwrap();
        let set = function(
            0x03,
            vec![
                Value::Str("panel".into()),
                Value::Str("WIDTH".into()),
                Value::Int(123),
            ],
        );
        assert_eq!(vm.eval(&set).unwrap(), Value::Flag(true));
        assert_eq!(vm.objects["panel"].number(6, 0), 123);
        let missing = function(
            0x03,
            vec![
                Value::Str("absent".into()),
                Value::Str("WIDTH".into()),
                Value::Int(1),
            ],
        );
        assert_eq!(vm.eval(&missing).unwrap(), Value::Flag(false));

        vm.open_menu(
            &BTreeMap::from([
                (1, string("route")),
                (0x33, string("Home\nPier")),
                (0x49, string("selected.lsb")),
            ]),
            false,
        )
        .unwrap();
        assert_eq!(
            vm.eval(&function(
                0x18,
                vec![Value::Str("route".into()), Value::Int(1)]
            ))
            .unwrap(),
            Value::Flag(false)
        );
        assert_eq!(
            vm.eval(&function(
                0x19,
                vec![Value::Str("route".into()), Value::Int(1), Value::Flag(true)]
            ))
            .unwrap(),
            Value::Flag(true)
        );
        assert_eq!(
            vm.eval(&function(
                0x18,
                vec![Value::Str("route".into()), Value::Int(1)]
            ))
            .unwrap(),
            Value::Flag(true)
        );
        for (choice, expected) in [("Pier", 1), ("Home", 0), ("Nope", -1)] {
            assert_eq!(
                vm.eval(&function(
                    0x2f,
                    vec![Value::Str("route".into()), Value::Str(choice.into())]
                ))
                .unwrap(),
                Value::Int(expected)
            );
        }
    }

    fn object(kind: ObjectKind, properties: BTreeMap<usize, Value>) -> Object {
        Object {
            kind,
            sequence: 1,
            properties,
            message_text: String::new(),
            message_spans: Vec::new(),
            indent_level: 0,
            div_align: None,
            div_pad_left: 0,
            div_pad_right: 0,
            div_no_height: false,
        }
    }

    #[test]
    fn tiled_surfaces_expand_into_clipped_layers() {
        let mut properties = BTreeMap::from([
            (3, Value::Str("bg.gal".into())),
            (4, Value::Int(10)),
            (5, Value::Int(20)),
            (6, Value::Int(64)),
            (7, Value::Int(48)),
            (GLYPH_WIDTH, Value::Int(16)),
            (GLYPH_HEIGHT, Value::Int(16)),
            (SCROLL_X, Value::Int(3)),
        ]);
        let tile = object(ObjectKind::Tile, properties.clone());
        let layers = tile_layers(&tile, 10, 20);
        assert_eq!(layers.len(), 15);
        assert_eq!((layers[0].left, layers[0].top), (7, 20));
        assert_eq!(layers[0].clip, Some([10, 20, 13, 16]));
        for layer in &layers {
            let clip = layer.clip.expect("tiles carry a clip rect");
            assert!(clip[0] >= 10 && clip[1] >= 20);
            assert!(clip[0] + clip[2] <= 74 && clip[1] + clip[3] <= 68);
            assert!(matches!(layer.content, LayerContent::Image { .. }));
        }
        // An over-large surface falls back to one clipped copy of SOURCE.
        properties.insert(6, Value::Int(100_000));
        properties.insert(7, Value::Int(100_000));
        let layers = tile_layers(&object(ObjectKind::Tile, properties), 10, 20);
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].clip, Some([10, 20, 100_000, 100_000]));
        assert!(tile_layers(&object(ObjectKind::Tile, BTreeMap::new()), 0, 0).is_empty());
    }

    #[test]
    fn slider_gauge_and_scrollbar_emit_track_and_thumb_geometry() {
        let slider = object(
            ObjectKind::Slider,
            BTreeMap::from([
                (4, Value::Int(0)),
                (5, Value::Int(0)),
                (6, Value::Int(100)),
                (7, Value::Int(10)),
                (MIN_VALUE, Value::Int(0)),
                (MAX_VALUE, Value::Int(100)),
                (CURRENT_VALUE, Value::Int(50)),
                (ORIENTATION, Value::Int(0)),
                (BAR_SIZE, Value::Int(10)),
                (THUMB_SOURCE, Value::Str("thumb.gal".into())),
            ]),
        );
        let layers = bar_layers(&slider, 0, 0, ObjectKind::Slider);
        assert_eq!(layers.len(), 2);
        assert!(matches!(layers[0].content, LayerContent::Fill { .. }));
        assert_eq!(layers[0].clip, None);
        assert_eq!((layers[1].left, layers[1].top), (45, 0));
        assert_eq!(layers[1].clip, Some([45, 0, 10, 10]));
        assert!(
            matches!(&layers[1].content, LayerContent::Image { source, .. } if source == "thumb.gal")
        );

        let gauge = object(
            ObjectKind::Gauge,
            BTreeMap::from([
                (6, Value::Int(10)),
                (7, Value::Int(100)),
                (MIN_VALUE, Value::Int(0)),
                (MAX_VALUE, Value::Int(100)),
                (CURRENT_VALUE, Value::Int(75)),
                (ORIENTATION, Value::Int(1)),
                (BAR_SIZE, Value::Int(10)),
            ]),
        );
        let layers = bar_layers(&gauge, 3, 4, ObjectKind::Gauge);
        assert_eq!(layers.len(), 2);
        assert!(matches!(
            layers[1].content,
            LayerContent::Fill {
                width: 10,
                height: 75,
                ..
            }
        ));
        assert_eq!((layers[1].left, layers[1].top), (3, 29));

        let scrollbar = object(
            ObjectKind::Scrollbar,
            BTreeMap::from([(4, Value::Int(1)), (5, Value::Int(2))]),
        );
        let layers = bar_layers(&scrollbar, 1, 2, ObjectKind::Scrollbar);
        assert_eq!(layers.len(), 2);
        assert!(matches!(
            layers[0].content,
            LayerContent::Fill {
                width: 100,
                height: 16,
                ..
            }
        ));
    }

    #[test]
    fn non_root_captions_memos_and_cg_captions_become_text_layers() {
        let mut vm = program_vm(vec![Command::Terminate]);
        for command in [
            Command::Box(BTreeMap::from([
                (1, string("panel")),
                (6, number(10)),
                (7, number(10)),
                (9, number(0xff00)),
            ])),
            Command::Caption(BTreeMap::from([
                (1, string("title")),
                (TEXT, string("RootTitle")),
            ])),
            Command::Caption(BTreeMap::from([
                (1, string("label")),
                (2, string("panel")),
                (4, number(5)),
                (5, number(6)),
                (TEXT, string("CaptionText")),
            ])),
            Command::CgCaption(BTreeMap::from([
                (1, string("cg")),
                (2, string("panel")),
                (TEXT, string("CgText")),
            ])),
            Command::Memo(BTreeMap::from([
                (1, string("memo")),
                (2, string("panel")),
                (READ_ONLY, number(1)),
                (TEXT, string("MemoText")),
            ])),
        ] {
            vm.execute(&instruction(command)).unwrap();
        }
        assert_eq!(vm.scene.title.as_deref(), Some("RootTitle"));
        vm.update_messages();
        let messages = vm.scene.message_layers.as_deref().unwrap();
        let named = |name: &str| messages.iter().find(|layer| layer.name == name);
        assert_eq!(named("label").unwrap().text, "CaptionText");
        assert_eq!(named("cg").unwrap().text, "CgText");
        assert_eq!(named("memo").unwrap().text, "MemoText");
        assert!(named("title").is_none(), "root caption is the scene title");
        assert!(named("panel").is_none());
    }

    #[test]
    fn save_screen_and_copy_file_turn_into_host_requests() {
        let mut vm = program_vm(vec![Command::Terminate]);
        assert_eq!(
            vm.eval(&function(
                0x89,
                vec![
                    Value::Str("Mem:shot.GAL".into()),
                    Value::Int(200),
                    Value::Int(150),
                    Value::Flag(true)
                ]
            ))
            .unwrap(),
            Value::Flag(true)
        );
        assert_eq!(
            vm.eval(&function(
                0x9e,
                vec![
                    Value::Str("mem:__savescr.gal".into()),
                    Value::Str("save:__savescr3.gal".into())
                ]
            ))
            .unwrap(),
            Value::Flag(true)
        );
        let scene = vm.resume().unwrap();
        assert_eq!(
            scene.captures,
            [ScreenCapture {
                name: "Mem:shot.GAL".into(),
                width: 200,
                height: 150,
                back: true,
                back_frame: None,
            }]
        );
        assert_eq!(
            scene.file_copies,
            [FileCopy {
                from: "mem:__savescr.gal".into(),
                to: "save:__savescr3.gal".into(),
            }]
        );
        // The serialized contract the Android host parses uses plain snake_case keys.
        let json = serde_json::to_value(scene).unwrap();
        assert_eq!(
            json["captures"],
            json!([{"name": "Mem:shot.GAL", "width": 200, "height": 150, "back": true}])
        );
        assert_eq!(
            json["file_copies"],
            json!([{"from": "mem:__savescr.gal", "to": "save:__savescr3.gal"}])
        );
        // Requests are handed to exactly one scene, then cleared.
        vm.eval(&function(0x89, vec![Value::Str("mem:next.gal".into())]))
            .unwrap();
        let next = vm.resume().unwrap();
        assert_eq!(next.captures.len(), 1);
        assert_eq!(next.captures[0].name, "mem:next.gal");
        assert_eq!(next.captures[0].width, 0);
        assert_eq!(next.captures[0].height, 0);
        assert!(!next.captures[0].back);
        assert!(next.file_copies.is_empty());
    }

    #[test]
    fn game_save_and_load_commands_become_single_scene_requests() {
        let mut vm = program_vm(vec![
            Command::GameSave {
                slot: string("3"),
                page: "save.lsb".into(),
                label: 46,
                caption: string("4. 12/24 13:45 label"),
            },
            Command::GameLoad(number(3)),
            text_command(vec![Word::Text("saved".into())]),
            wait_for(literal(Value::Flag(true)), 0),
            text_command(vec![Word::Text("next".into())]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "saved");
        assert_eq!(
            scene.save_requests,
            [SaveRequest {
                slot: 3,
                caption: "4. 12/24 13:45 label".into(),
                page: Some("save.lsb".into()),
                label: Some(46),
            }]
        );
        assert_eq!(scene.load_requests, [LoadRequest { slot: 3 }]);
        let json = serde_json::to_value(scene).unwrap();
        assert_eq!(
            json["save_requests"],
            json!([{"slot": 3, "caption": "4. 12/24 13:45 label", "page": "save.lsb", "label": 46}])
        );
        assert_eq!(json["load_requests"], json!([{"slot": 3}]));

        // Requests are handed to exactly one scene, then cleared so replaying
        // the history cannot re-trigger a save or load.
        let next = vm.advance(None).unwrap();
        assert!(next.text.ends_with("next"));
        assert!(next.save_requests.is_empty());
        assert!(next.load_requests.is_empty());
        assert!(serde_json::to_value(next).unwrap().get("save_requests").is_none());
    }

    #[test]
    fn game_save_with_an_unusable_slot_warns_instead_of_requesting() {
        let mut vm = program_vm(vec![
            Command::GameSave {
                slot: string("not a slot"),
                page: String::new(),
                label: 0,
                caption: string("caption"),
            },
            Command::GameLoad(number(-1)),
            text_command(vec![Word::Text("done".into())]),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert!(scene.save_requests.is_empty());
        assert!(scene.load_requests.is_empty());
        assert!(scene
            .warnings
            .iter()
            .any(|warning| warning.contains("GameSave (0x26)")));
        assert!(scene
            .warnings
            .iter()
            .any(|warning| warning.contains("GameLoad (0x27)")));
    }

    fn native_slot_folder(label: &str) -> std::path::PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let folder = std::env::temp_dir().join(format!(
            "livemaker-script-slot-{label}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(folder.join("livemaker-saves/native")).unwrap();
        folder
    }

    #[test]
    fn get_save_caption_reads_the_native_slot_file() {
        let folder = native_slot_folder("caption");
        let path = folder.join("livemaker-saves/native/slot-3.json");
        std::fs::write(
            &path,
            r#"{"version":1,"slot":3,"caption":"4. 12/24 13:45 Save","inputs":[]}"#,
        )
        .unwrap();

        let mut vm = program_vm(vec![Command::Terminate]);
        // Without a game folder the bridge has nothing to read.
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Int(3)])).unwrap(),
            Value::Str(String::new())
        );
        vm.set_game_folder(&folder);
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Int(3)])).unwrap(),
            Value::Str("4. 12/24 13:45 Save".into())
        );
        // Slot expressions may be numeric strings; the canonical value is used.
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Str("03".into())]))
                .unwrap(),
            Value::Str("4. 12/24 13:45 Save".into())
        );
        // Unused, out-of-range and malformed slots are empty, not errors.
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Int(2)])).unwrap(),
            Value::Str(String::new())
        );
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Int(-1)])).unwrap(),
            Value::Str(String::new())
        );
        assert_eq!(
            vm.eval(&function(0x1b, vec![Value::Str("x".into())]))
                .unwrap(),
            Value::Str(String::new())
        );
        assert_eq!(
            vm.eval(&function(0x1b, vec![])).unwrap(),
            Value::Str(String::new())
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn list_save_caption_reports_the_used_slot_count() {
        let folder = native_slot_folder("list");
        for slot in [0, 2] {
            std::fs::write(
                folder.join(format!("livemaker-saves/native/slot-{slot}.json")),
                format!(r#"{{"caption":"slot {slot}"}}"#),
            )
            .unwrap();
        }
        let mut vm = program_vm(vec![Command::Terminate]);
        vm.set_game_folder(&folder);
        assert_eq!(
            vm.eval(&function(
                0x86,
                vec![
                    Value::Array(Arc::new(Vec::new())),
                    Value::Array(Arc::new(Vec::new()))
                ]
            ))
            .unwrap(),
            Value::Int(2)
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn save_screen_back_flag_snapshots_visible_back_buffer_layers() {
        let mut vm = program_vm(vec![
            Command::Image(BTreeMap::from([
                (1, string("bg_back")),
                (2, string("\x01")),
                (3, string("cg\\back.gal")),
            ])),
            Command::Image(BTreeMap::from([
                (1, string("sprite_back")),
                (2, string("\x01")),
                (4, number(40)),
                (5, number(20)),
                (3, string("cg\\chara.gal")),
            ])),
            Command::Image(BTreeMap::from([
                (1, string("bg_front")),
                (3, string("cg\\front.gal")),
            ])),
            Command::Calc(function(
                0x89,
                vec![
                    Value::Str("mem:back_thumb.gal".into()),
                    Value::Int(160),
                    Value::Int(0),
                    Value::Flag(true),
                ],
            )),
            Command::Terminate,
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.captures.len(), 1);
        let capture = &scene.captures[0];
        assert_eq!(capture.name, "mem:back_thumb.gal");
        assert_eq!((capture.width, capture.height, capture.back), (160, 0, true));
        let back_frame = capture
            .back_frame
            .as_ref()
            .expect("back buffer snapshot must be attached");
        assert_eq!(back_frame.background.as_deref(), Some("cg\\back.gal"));
        assert_eq!(back_frame.image_layers.len(), 1);
        assert_eq!(
            (back_frame.image_layers[0].left, back_frame.image_layers[0].top),
            (40, 20)
        );
    }

    #[test]
    fn list_save_caption_writes_output_arrays_and_reports_count() {
        let folder = native_slot_folder("list_out");
        for (slot, caption) in [(1, "first"), (4, "fourth")] {
            std::fs::write(
                folder.join(format!("livemaker-saves/native/slot-{slot}.json")),
                format!(r#"{{"caption":"{caption}"}}"#),
            )
            .unwrap();
        }
        let mut vm = program_vm(vec![Command::Terminate]);
        vm.set_game_folder(&folder);
        vm.variables
            .assign("slots".into(), Value::Array(Arc::new(vec![Value::Int(99)])))
            .unwrap();
        vm.variables
            .assign(
                "caps".into(),
                Value::Array(Arc::new(vec![Value::Str("stale".into())])),
            )
            .unwrap();
        let expr = Expression(vec![Operation {
            opcode: 0x10,
            destination: String::new(),
            function: Some(0x86),
            args: vec![
                Operand::Variable("slots".into()),
                Operand::Variable("caps".into()),
            ],
        }]);
        assert_eq!(vm.eval(&expr).unwrap(), Value::Int(2));
        assert_eq!(
            vm.variables.read("slots").unwrap(),
            Value::Array(Arc::new(vec![Value::Int(1), Value::Int(4)]))
        );
        assert_eq!(
            vm.variables.read("caps").unwrap(),
            Value::Array(Arc::new(vec![
                Value::Str("first".into()),
                Value::Str("fourth".into()),
            ]))
        );
        // Removing all slots clears both arrays on the next call.
        std::fs::remove_file(folder.join("livemaker-saves/native/slot-1.json")).unwrap();
        std::fs::remove_file(folder.join("livemaker-saves/native/slot-4.json")).unwrap();
        assert_eq!(vm.eval(&expr).unwrap(), Value::Int(0));
        assert_eq!(
            vm.variables.read("slots").unwrap(),
            Value::Array(Arc::new(Vec::new()))
        );
        assert_eq!(
            vm.variables.read("caps").unwrap(),
            Value::Array(Arc::new(Vec::new()))
        );
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn repeated_empty_save_name_submissions_do_not_overflow_call_stack() {
        // Mirrors a save-name dialog whose OK callback jumps back to the wait
        // loop instead of exiting when the edit box is blank.
        let mut vm = program_vm(vec![
            Command::Declare {
                name: "done".into(),
                kind: 1,
                initial: number(0),
                scope: 0,
            },
            Command::Declare {
                name: "saved_count".into(),
                kind: 1,
                initial: number(0),
                scope: 0,
            },
            Command::Box(BTreeMap::from([(1, string("dlg"))])),
            Command::Edit(BTreeMap::from([
                (1, string("dlg_edit")),
                (2, string("dlg")),
                (TEXT, string("")),
            ])),
            Command::Button(BTreeMap::from([
                (1, string("dlg_ok")),
                (2, string("dlg")),
                (TEXT, string("OK")),
                (HANDLE_KEY, number(1)),
                (TIMER_CALLBACK, string("start.lsb:on_ok")),
            ])),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "@ActiveCompo".into(),
                function: None,
                args: vec![Operand::Literal(Value::Str("dlg_edit".into()))],
            }])),
            Command::Label("wait_loop".into()),
            wait_for(
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("done".into()),
                        Operand::Literal(Value::Int(0)),
                    ],
                }]),
                0,
            ),
            Command::Calc(Expression(vec![Operation {
                opcode: 2,
                destination: "saved_count".into(),
                function: None,
                args: vec![
                    Operand::Variable("saved_count".into()),
                    Operand::Literal(Value::Int(1)),
                ],
            }])),
            Command::Terminate,
            Command::Label("on_ok".into()),
            Command::GetProperty {
                name: string("dlg_edit"),
                property: string("TEXT"),
                result: "entered".into(),
            },
            Command::Jump(
                Target {
                    path: "start.lsb".into(),
                    line: 6,
                },
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("entered".into()),
                        Operand::Literal(Value::Str(String::new())),
                    ],
                }]),
            ),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "done".into(),
                function: None,
                args: vec![Operand::Literal(Value::Int(1))],
            }])),
            Command::Exit(literal(Value::Flag(true))),
        ]);
        let initial = vm.advance(None).unwrap();
        assert!(initial.text_input.is_some());
        for _ in 0..100 {
            let scene = vm.submit_text(Some(&[String::new()])).unwrap();
            assert!(scene.text_input.is_some());
            assert!(
                vm.calls.len() <= 2,
                "call stack grew to {} on repeated empty submissions",
                vm.calls.len()
            );
        }
        let finished = vm.submit_text(Some(&["Hero".into()])).unwrap();
        assert!(finished.finished);
        assert_eq!(vm.variables.read("saved_count").unwrap(), Value::Int(1));
    }

    #[test]
    fn nested_different_dialogs_preserve_their_call_frames() {
        let mut vm = program_vm(vec![
            Command::Declare {
                name: "outer_done".into(),
                kind: 1,
                initial: number(0),
                scope: 0,
            },
            Command::Declare {
                name: "inner_done".into(),
                kind: 1,
                initial: number(0),
                scope: 0,
            },
            Command::Declare {
                name: "confirmed".into(),
                kind: 1,
                initial: number(0),
                scope: 0,
            },
            Command::Box(BTreeMap::from([(1, string("outer"))])),
            Command::Edit(BTreeMap::from([
                (1, string("outer_edit")),
                (2, string("outer")),
            ])),
            Command::Button(BTreeMap::from([
                (1, string("outer_ok")),
                (2, string("outer")),
                (TEXT, string("OK")),
                (HANDLE_KEY, number(1)),
                (TIMER_CALLBACK, string("start.lsb:outer_ok")),
            ])),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "@ActiveCompo".into(),
                function: None,
                args: vec![Operand::Literal(Value::Str("outer_edit".into()))],
            }])),
            wait_for(
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("outer_done".into()),
                        Operand::Literal(Value::Int(0)),
                    ],
                }]),
                0,
            ),
            Command::Terminate,
            Command::Label("outer_ok".into()),
            Command::Box(BTreeMap::from([(1, string("inner"))])),
            Command::Button(BTreeMap::from([
                (1, string("inner_ok")),
                (2, string("inner")),
                (TEXT, string("Confirm")),
                (HANDLE_KEY, number(1)),
                (TIMER_CALLBACK, string("start.lsb:inner_ok")),
            ])),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "@ActiveCompo".into(),
                function: None,
                args: vec![Operand::Literal(Value::Str("inner_ok".into()))],
            }])),
            wait_for(
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("inner_done".into()),
                        Operand::Literal(Value::Int(0)),
                    ],
                }]),
                0,
            ),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "confirmed".into(),
                function: None,
                args: vec![Operand::Literal(Value::Int(1))],
            }])),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "outer_done".into(),
                function: None,
                args: vec![Operand::Literal(Value::Int(1))],
            }])),
            Command::Exit(literal(Value::Flag(true))),
            Command::Label("inner_ok".into()),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "inner_done".into(),
                function: None,
                args: vec![Operand::Literal(Value::Int(1))],
            }])),
            Command::Exit(literal(Value::Flag(true))),
        ]);
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text_input.as_ref().unwrap().fields.len(), 1);
        let confirm = vm.submit_text(Some(&["Slot 1".into()])).unwrap();
        assert_eq!(confirm.text_input.as_ref().unwrap().fields.len(), 0);
        assert_eq!(confirm.text_input.as_ref().unwrap().submit_label, "Confirm");
        let done = vm.submit_text(Some(&[])).unwrap();
        assert!(done.finished);
        assert_eq!(vm.variables.read("confirmed").unwrap(), Value::Int(1));
    }

    #[test]
    fn slider_and_scrollbar_expose_controls_and_invoke_callbacks() {
        let mut vm = program_vm(vec![
            Command::Declare {
                name: "speed".into(),
                kind: 1,
                initial: number(20),
                scope: 0,
            },
            Command::Declare {
                name: "last_sender".into(),
                kind: 4,
                initial: string(""),
                scope: 0,
            },
            Command::Slider(BTreeMap::from([
                (1, string("speed_slider")),
                (4, number(100)),
                (5, number(200)),
                (6, number(200)),
                (7, number(20)),
                (MIN_VALUE, number(0)),
                (MAX_VALUE, number(100)),
                (CURRENT_VALUE, number(20)),
                (BAR_SIZE, number(16)),
                (TIMER_CALLBACK, string("start.lsb:on_speed")),
            ])),
            Command::Scrollbar(BTreeMap::from([
                (1, string("log_scroll")),
                (4, number(580)),
                (5, number(40)),
                (6, number(16)),
                (7, number(300)),
                (MIN_VALUE, number(0)),
                (MAX_VALUE, number(50)),
                (CURRENT_VALUE, number(0)),
                (ORIENTATION, number(1)),
                (BAR_SIZE, number(24)),
                (ON_RELEASE, string("start.lsb:on_scroll")),
            ])),
            wait_for(literal(Value::Flag(true)), 0),
            Command::Terminate,
            Command::Label("on_speed".into()),
            Command::GetProperty {
                name: string("speed_slider"),
                property: string("VALUE"),
                result: "speed".into(),
            },
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "last_sender".into(),
                function: None,
                args: vec![Operand::Variable("@Sender".into())],
            }])),
            Command::Exit(literal(Value::Flag(true))),
            Command::Label("on_scroll".into()),
            Command::Calc(Expression(vec![Operation {
                opcode: 1,
                destination: "last_sender".into(),
                function: None,
                args: vec![Operand::Variable("@Sender".into())],
            }])),
            Command::Exit(literal(Value::Flag(true))),
        ]);
        let initial = vm.advance(None).unwrap();
        assert_eq!(initial.sliders.len(), 2);
        assert_eq!(
            initial.sliders[0],
            SliderControl {
                name: "speed_slider".into(),
                left: 100,
                top: 200,
                width: 200,
                height: 20,
                vertical: false,
                min: 0,
                max: 100,
                value: 20,
                bar_size: 16,
            }
        );
        assert!(initial.sliders[1].vertical);
        // Dragging updates the property, clamps out-of-range values, and runs OnNotify.
        let updated = vm.set_slider("speed_slider", 130).unwrap();
        assert_eq!(updated.sliders[0].value, 100);
        assert_eq!(vm.variables.read("speed").unwrap(), Value::Int(100));
        assert_eq!(
            vm.variables.read("last_sender").unwrap(),
            Value::Str("speed_slider".into())
        );
        // Scrollbar triggers OnRelease and updates its value.
        let scrolled = vm.set_slider("log_scroll", 25).unwrap();
        assert_eq!(scrolled.sliders[1].value, 25);
        assert_eq!(
            vm.variables.read("last_sender").unwrap(),
            Value::Str("log_scroll".into())
        );
        // JSON serialization of Input::Slider round-trips cleanly.
        let encoded = serde_json::to_string(&crate::Input::Slider {
            slider: "speed_slider".into(),
            value: 45,
        })
        .unwrap();
        let decoded: crate::Input = serde_json::from_str(&encoded).unwrap();
        assert_eq!(
            decoded,
            crate::Input::Slider {
                slider: "speed_slider".into(),
                value: 45,
            }
        );
    }

    #[test]
    fn invalid_save_screen_and_copy_file_arguments_degrade_to_warnings() {
        let mut vm = program_vm(vec![Command::Terminate]);
        assert_eq!(
            vm.eval(&function(0x89, vec![])).unwrap(),
            Value::Flag(false)
        );
        assert_eq!(
            vm.eval(&function(0x89, vec![Value::Int(0), Value::Int(1)]))
                .unwrap(),
            Value::Flag(true)
        );
        assert_eq!(
            vm.eval(&function(
                0x89,
                vec![Value::Str("shot.gal".into()), Value::Int(-1)]
            ))
            .unwrap(),
            Value::Flag(false)
        );
        assert_eq!(
            vm.eval(&function(0x9e, vec![Value::Str("mem:a.gal".into())]))
                .unwrap(),
            Value::Flag(false)
        );
        assert_eq!(
            vm.eval(&function(
                0x9e,
                vec![Value::Str("mem:a.gal".into()), Value::Str(String::new())]
            ))
            .unwrap(),
            Value::Flag(false)
        );
        let scene = vm.resume().unwrap();
        assert_eq!(scene.captures.len(), 1);
        assert_eq!(scene.captures[0].name, "0");
        assert!(scene.file_copies.is_empty());
        for needle in ["SaveScreen", "CopyFile"] {
            assert!(
                scene
                    .warnings
                    .iter()
                    .any(|warning| warning.contains(needle)),
                "missing {needle}: {:?}",
                scene.warnings
            );
        }
    }

    #[test]
    fn desktop_system_functions_degrade_to_warnings() {
        let mut vm = program_vm(vec![Command::Terminate]);
        assert_eq!(
            vm.eval(&function(
                0x87,
                vec![Value::Str("http://example.invalid".into())]
            ))
            .unwrap(),
            Value::Empty
        );
        assert_eq!(
            vm.eval(&function(
                0x7d,
                vec![Value::Str("wall.gal".into()), Value::Int(1)]
            ))
            .unwrap(),
            Value::Flag(false)
        );
        for opcode in [0x94, 0x95, 0x96] {
            assert_eq!(
                vm.eval(&function(opcode, vec![Value::Str("path".into())]))
                    .unwrap(),
                Value::Flag(false)
            );
        }
        let scene = vm.resume().unwrap();
        for needle in ["OpenUrl", "SetWallPaper", "File dialogs"] {
            assert!(
                scene
                    .warnings
                    .iter()
                    .any(|warning| warning.contains(needle)),
                "missing {needle}: {:?}",
                scene.warnings
            );
        }
    }

    #[test]
    fn vm_snapshot_round_trips_full_runtime_state_losslessly() {
        use super::expression::{Operand, Operation};

        let make_vm = || {
            let mut vm = Vm::new("main.lsb").unwrap();
            let mut program = Program {
                version: 117,
                flags: 0,
                instructions: vec![
                    instruction(Command::Declare {
                        name: "SCORE".into(),
                        kind: 1,
                        initial: number(10),
                        scope: 0,
                    }),
                    instruction(Command::Declare {
                        name: "HERO".into(),
                        kind: 4,
                        initial: string("Fina"),
                        scope: 0,
                    }),
                    instruction(Command::Sound(BTreeMap::from([
                        (1, string("bgm")),
                        (3, string("sound\\town.ogg")),
                        (REPEAT, number(1)),
                        (VOLUME, number(800)),
                    ]))),
                    instruction(Command::MediaPlay(string("bgm"))),
                    instruction(Command::MessageBox(BTreeMap::from([
                        (1, string("msg")),
                        (4, number(10)),
                        (5, number(20)),
                        (6, number(400)),
                        (7, number(120)),
                    ]))),
                    instruction(Command::Slider(BTreeMap::from([
                        (1, string("vol")),
                        (4, number(20)),
                        (5, number(200)),
                        (6, number(200)),
                        (7, number(24)),
                        (MIN_VALUE, number(0)),
                        (MAX_VALUE, number(100)),
                        (CURRENT_VALUE, number(50)),
                    ]))),
                    instruction(Command::Text {
                        text: vec![Word::Text("first page".into()), Word::Variable("HERO".into())],
                        target: string("msg"),
                        history: Expression(Vec::new()),
                        wait: Expression(Vec::new()),
                        stop_event: Expression(Vec::new()),
                    }),
                    instruction(wait_for(literal(Value::Flag(true)), 0)),
                    instruction(Command::Calc(Expression(vec![Operation {
                        opcode: 2,
                        destination: "SCORE".into(),
                        function: None,
                        args: vec![Operand::Variable("SCORE".into()), Operand::Literal(Value::Int(5))],
                    }]))),
                    instruction(Command::Text {
                        text: vec![Word::Text("after ".into()), Word::Variable("SCORE".into())],
                        target: string("msg"),
                        history: Expression(Vec::new()),
                        wait: Expression(Vec::new()),
                        stop_event: Expression(Vec::new()),
                    }),
                    instruction(Command::Terminate),
                ],
                labels: HashMap::new(),
                warnings: Vec::new(),
            };
            program.labels.insert(1, 0);
            vm.scripts
                .insert("main.lsb".into(), Script::Loaded(Arc::new(program)));
            vm.insert_text_resource("items.tsv", b"ID\tNAME\n1\tHerb\n")
                .unwrap();
            vm
        };

        let mut live = make_vm();
        // Create & mutate a database table before yielding.
        assert_eq!(
            live.eval(&function(0x57, vec![Value::Str("items".into()), Value::Flag(false)]))
                .unwrap(),
            Value::Flag(true)
        );
        assert_eq!(
            live.eval(&function(0x6b, vec![Value::Str("items.tsv".into())]))
                .unwrap(),
            Value::Flag(true)
        );
        assert_eq!(
            live.eval(&function(
                0x73,
                vec![
                    Value::Str("items".into()),
                    Value::Str("ID".into()),
                    Value::Str("1".into()),
                    Value::Flag(false),
                    Value::Flag(false),
                    Value::Str("NAME".into()),
                    Value::Str("Potion".into()),
                ]
            ))
            .unwrap(),
            Value::Flag(true)
        );

        let before = live.advance(None).unwrap().clone();
        assert_eq!(before.text, "first pageFina");
        assert_eq!(before.audio.len(), 1);
        assert_eq!(before.audio[0].source, "sound\\town.ogg");
        assert_eq!(before.sliders.len(), 1);
        assert_eq!(before.sliders[0].value, 50);

        let json = serde_json::to_string(&live.snapshot().unwrap()).unwrap();
        let parsed: VmSnapshot = serde_json::from_str(&json).unwrap();
        let mut restored = make_vm();
        let restored_scene = restored.restore_snapshot(parsed).unwrap().clone();
        assert_eq!(
            serde_json::to_string(&restored_scene).unwrap(),
            serde_json::to_string(&before).unwrap()
        );
        // Verify database mutation survived snapshot round-trip.
        assert_eq!(
            restored
                .eval(&function(
                    0x72,
                    vec![
                        Value::Str("items".into()),
                        Value::Str("ID".into()),
                        Value::Str("1".into()),
                        Value::Flag(false),
                        Value::Flag(false),
                        Value::Str("NAME".into()),
                        Value::Str("missing".into()),
                    ]
                ))
                .unwrap(),
            Value::Str("Potion".into())
        );
        // Continuing both VMs must produce identical next scenes.
        let live_next = serde_json::to_string(live.advance(None).unwrap()).unwrap();
        let restored_next = serde_json::to_string(restored.advance(None).unwrap()).unwrap();
        assert_eq!(restored_next, live_next);
        assert!(restored_next.contains("after 15"));
    }

    #[test]
    fn vm_snapshot_long_session_exceeding_5000_steps_restores_losslessly() {
        use super::expression::{Operand, Operation};

        let make_loop_vm = || {
            let mut vm = Vm::new("loop.lsb").unwrap();
            let program = Program {
                version: 117,
                flags: 0,
                instructions: vec![
                    instruction(Command::Declare {
                        name: "STEP".into(),
                        kind: 1,
                        initial: number(0),
                        scope: 0,
                    }),
                    instruction(Command::Label("loop".into())),
                    instruction(Command::Calc(Expression(vec![Operation {
                        opcode: 2,
                        destination: "STEP".into(),
                        function: None,
                        args: vec![
                            Operand::Variable("STEP".into()),
                            Operand::Literal(Value::Int(1)),
                        ],
                    }]))),
                    instruction(Command::ClearText(Expression(Vec::new()))),
                    instruction(Command::Text {
                        text: vec![Word::Text("step=".into()), Word::Variable("STEP".into())],
                        target: Expression(Vec::new()),
                        history: Expression(Vec::new()),
                        wait: Expression(Vec::new()),
                        stop_event: Expression(Vec::new()),
                    }),
                    instruction(wait_for(literal(Value::Flag(true)), 0)),
                    instruction(Command::Jump(
                        Target {
                            path: String::new(),
                            line: 1,
                        },
                        Expression(Vec::new()),
                    )),
                ],
                labels: HashMap::from([(1, 1)]),
                warnings: Vec::new(),
            };
            vm.scripts
                .insert("loop.lsb".into(), Script::Loaded(Arc::new(program)));
            vm
        };

        let mut vm = make_loop_vm();
        let first = vm.advance(None).unwrap();
        assert_eq!(first.text, "step=1");
        // Advance past MAX_INPUTS (4096) to 5,050 steps total.
        for _ in 1..5050 {
            vm.advance(None).unwrap();
        }
        assert_eq!(vm.scene.text, "step=5050");

        let json = serde_json::to_string(&vm.snapshot().unwrap()).unwrap();
        let snap: VmSnapshot = serde_json::from_str(&json).unwrap();
        let mut restored = make_loop_vm();
        assert_eq!(restored.restore_snapshot(snap).unwrap().text, "step=5050");

        for expected in 5051..=5060 {
            let live_text = vm.advance(None).unwrap().text.clone();
            let restored_text = restored.advance(None).unwrap().text.clone();
            assert_eq!(live_text, format!("step={expected}"));
            assert_eq!(restored_text, live_text);
        }
    }

    #[test]
    fn game_save_resume_target_snapshot_jumps_to_compiled_page_and_label() {
        let make_vm = || {
            let mut vm = Vm::new("main.lsb").unwrap();
            let main_prog = Program {
                version: 117,
                flags: 0,
                instructions: vec![
                    instruction(Command::Declare {
                        name: "GOLD".into(),
                        kind: 1,
                        initial: number(2482),
                        scope: 0,
                    }),
                    instruction(Command::Call {
                        target: Target {
                            path: "save_menu.lsb".into(),
                            line: 0,
                        },
                        result: String::new(),
                        condition: Expression(Vec::new()),
                        params: Vec::new(),
                    }),
                    instruction(Command::Terminate),
                ],
                labels: HashMap::new(),
                warnings: Vec::new(),
            };
            let save_menu = Program {
                version: 117,
                flags: 0,
                instructions: vec![
                    instruction(Command::GameSave {
                        slot: number(2),
                        page: "field.lsb".into(),
                        label: 7,
                        caption: string("3. Village"),
                    }),
                    instruction(text_command(vec![Word::Text("Save menu screen".into())])),
                    instruction(Command::Exit(Expression(Vec::new()))),
                ],
                labels: HashMap::new(),
                warnings: Vec::new(),
            };
            let field = Program {
                version: 117,
                flags: 0,
                instructions: vec![
                    instruction(text_command(vec![Word::Text("Wrong start".into())])),
                    instruction(Command::Label("resume_here".into())),
                    instruction(Command::Text {
                        text: vec![Word::Text("Field gold=".into()), Word::Variable("GOLD".into())],
                        target: Expression(Vec::new()),
                        history: Expression(Vec::new()),
                        wait: Expression(Vec::new()),
                        stop_event: Expression(Vec::new()),
                    }),
                    instruction(Command::Terminate),
                ],
                labels: HashMap::from([(7, 1)]),
                warnings: Vec::new(),
            };
            vm.scripts
                .insert("main.lsb".into(), Script::Loaded(Arc::new(main_prog)));
            vm.scripts
                .insert("save_menu.lsb".into(), Script::Loaded(Arc::new(save_menu)));
            vm.scripts
                .insert("field.lsb".into(), Script::Loaded(Arc::new(field)));
            vm
        };

        let mut vm = make_vm();
        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.text, "Save menu screen");
        assert_eq!(
            scene.save_requests,
            [SaveRequest {
                slot: 2,
                caption: "3. Village".into(),
                page: Some("field.lsb".into()),
                label: Some(7),
            }]
        );
        let snap = vm.save_snapshot(2).expect("resume-target snapshot captured").clone();
        assert_eq!(
            snap.resume_target,
            Some(ResumeTarget {
                page: "field.lsb".into(),
                label: 7,
            })
        );
        let serialized = serde_json::to_string(&snap).unwrap();
        let decoded: VmSnapshot = serde_json::from_str(&serialized).unwrap();

        let mut fresh = make_vm();
        let resumed = fresh.restore_snapshot(decoded).unwrap();
        assert_eq!(resumed.text, "Field gold=2482");
        assert!(resumed.save_requests.is_empty());
    }

    #[test]
    fn corrupt_snapshots_are_rejected_without_mutating_live_vm() {
        let mut vm = program_vm(vec![
            text_command(vec![Word::Text("alive".into())]),
            Command::Terminate,
        ]);
        assert_eq!(vm.advance(None).unwrap().text, "alive");
        let valid = vm.snapshot().unwrap();

        let mut wrong_ver = valid.clone();
        wrong_ver.version = SNAPSHOT_VERSION + 99;
        assert!(vm.restore_snapshot(wrong_ver).is_err());
        assert_eq!(vm.scene.text, "alive");

        let mut bad_json: serde_json::Value = serde_json::to_value(&valid).unwrap();
        bad_json["frame"]["pc"] = json!(9999);
        let bad_pc: VmSnapshot = serde_json::from_value(bad_json).unwrap();
        assert!(vm.restore_snapshot(bad_pc).is_err());
        assert_eq!(vm.scene.text, "alive");
    }

    #[test]
    fn tpword_rich_text_spans_inline_image_div_and_link_activation() {
        let mut vm = program_vm(vec![
            Command::MessageBox(BTreeMap::from([
                (1, string("box")),
                (4, number(10)),
                (5, number(20)),
                (6, number(400)),
                (7, number(120)),
                (0x22, string("link_cb.lsb")),
            ])),
            Command::Text {
                text: vec![
                    Word::Div {
                        align: 3, // center
                        padleft: 12,
                        padright: 8,
                        noheight: 0,
                    },
                    Word::Indent,
                    Word::StyledText {
                        text: "Click".into(),
                        style: Some(Box::new(TextDecorator {
                            color: Some(0x0000_00ff), // BGR red -> #FF0000
                            shadow_color: Some(0x0000_ff00),
                            font_size: Some(30),
                            bold: true,
                            italic: true,
                            underline: false,
                            strikeout: true,
                            outline_color: None,
                            font_family: Some("Mincho".into()),
                            ruby: Some("furi".into()),
                        })),
                        speed: 50,
                        link: Some(TextLink {
                            event: "glossary\r\nword1".into(),
                            label: "Term".into(),
                        }),
                    },
                    Word::Image(InlineImage {
                        source: "ui\\voice.gal".into(),
                        align: 3,
                        hover_source: Some("ui\\voice_h.gal".into()),
                        down_source: Some("ui\\voice_d.gal".into()),
                        margin_left: 2,
                        margin_right: 4,
                        margin_top: 0,
                        margin_bottom: 0,
                        speed: 0,
                        link: Some(TextLink {
                            event: "voice\r\n01".into(),
                            label: String::new(),
                        }),
                    }),
                    Word::Undent,
                ],
                target: string("box"),
                history: number(1),
                wait: number(1),
                stop_event: number(1),
            },
            Command::Terminate,
        ]);
        vm.scripts.insert(
            "link_cb.lsb".into(),
            Script::Loaded(Arc::new(Program {
                version: 117,
                flags: 0,
                instructions: vec![Instruction {
                    opcode: 0,
                    line: 0,
                    indent: 0,
                    muted: false,
                    not_update: false,
                    command: Command::Calc(Expression(vec![Operation {
                        opcode: 1,
                        destination: "clicked".into(),
                        function: None,
                        args: vec![Operand::Variable("@ParamStr".into())],
                    }])),
                }],
                labels: HashMap::new(),
                warnings: Vec::new(),
            })),
        );

        let scene = vm.advance(None).unwrap().clone();
        assert_eq!(scene.text, " Click");
        assert_eq!(scene.text_links.len(), 2);
        let layers = scene.message_layers.as_ref().unwrap();
        assert_eq!(layers.len(), 1);
        assert_eq!(layers[0].spans.len(), 2);
        let styled = &layers[0].spans[0];
        assert_eq!(styled.text, "Click");
        assert_eq!(styled.color.as_deref(), Some("#FF0000"));
        assert_eq!(styled.shadow_color.as_deref(), Some("#00FF00"));
        assert_eq!(styled.font_size, Some(30));
        assert!(styled.bold && styled.italic && styled.strikeout);
        assert_eq!(styled.ruby.as_deref(), Some("furi"));
        assert_eq!(styled.speed_ms, 50);
        assert_eq!(styled.align.as_deref(), Some("center"));
        assert_eq!((styled.pad_left, styled.pad_right), (28, 8));
        assert_eq!(styled.link_index, Some(0));
        let img_span = &layers[0].spans[1];
        assert_eq!(
            img_span.image.as_ref().map(|img| img.source.as_str()),
            Some("ui\\voice.gal")
        );
        assert_eq!(img_span.link_index, Some(1));

        // Snapshot round-trip preserves spans and links.
        let snap = vm.snapshot().unwrap();
        let encoded = serde_json::to_vec(&snap).unwrap();
        let decoded: VmSnapshot = serde_json::from_slice(&encoded).unwrap();
        let mut restored = program_vm(vec![Command::Terminate]);
        restored.scripts = std::mem::take(&mut vm.scripts);
        let restored_scene = restored.restore_snapshot(decoded).unwrap().clone();
        assert_eq!(restored_scene.text_links, scene.text_links);
        assert_eq!(restored_scene.message_layers, scene.message_layers);

        // Activating link 0 invokes the message box OnNotify callback with event args.
        restored.activate_link(0).unwrap();
        assert_eq!(
            restored.variables.read("clicked").unwrap(),
            Value::Array(Arc::new(vec![
                Value::Str("glossary".into()),
                Value::Str("word1".into()),
            ]))
        );
    }

    #[test]
    fn backlog_records_history_supports_callhist_format_clear_and_read_state() {
        let mut vm = program_vm(vec![
            Command::Declare {
                name: "speaker".into(),
                kind: 4,
                initial: string("Alice"),
                scope: 0,
            },
            Command::MessageBox(BTreeMap::from([
                (1, string("box")),
                (6, number(400)),
                (7, number(100)),
            ])),
            Command::MessageBox(BTreeMap::from([
                (1, string("histbox")),
                (6, number(400)),
                (7, number(300)),
                (0x30, number(0)),
            ])),
            Command::Label("start".into()),
            Command::Text {
                text: vec![
                    Word::History("speaker".into()),
                    Word::Text("First line".into()),
                    Word::Page,
                    Word::Text("Second line".into()),
                ],
                target: string("box"),
                history: number(1),
                wait: number(1),
                stop_event: number(1),
            },
            Command::FormatHistory(string("logfmt"), string("histbox")),
            Command::CallHist {
                target: string(""),
                index: number(0),
                count: number(2),
                cut_break: number(0),
                format_name: string("logfmt"),
            },
            wait_for(number(1), 0),
            Command::CallHist {
                target: string("missing_box"),
                index: number(0),
                count: number(0),
                cut_break: number(1),
                format_name: string(""),
            },
            wait_for(number(1), 0),
            Command::ClearHistory,
            Command::Jump(
                Target {
                    path: String::new(),
                    line: 3,
                },
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("looped".into()),
                        Operand::Literal(Value::Int(0)),
                    ],
                }]),
            ),
            Command::ClrRead,
            Command::Jump(
                Target {
                    path: String::new(),
                    line: 3,
                },
                Expression(vec![Operation {
                    opcode: 0x0c,
                    destination: String::new(),
                    function: None,
                    args: vec![
                        Operand::Variable("looped".into()),
                        Operand::Literal(Value::Int(1)),
                    ],
                }]),
            ),
            Command::Terminate,
        ]);
        vm.variables.assign("looped".into(), Value::Int(0)).unwrap();

        // Page 1: unread, speaker captured into backlog without leaking into scene.text.
        let s1 = vm.advance(None).unwrap().clone();
        assert!(!s1.is_read);
        assert_eq!(s1.text, "First line");
        assert_eq!(s1.history.len(), 1);
        assert_eq!(s1.history[0].speaker.as_deref(), Some("Alice"));
        assert_eq!(s1.history[0].text, "First line");

        // Page 2: second history entry committed.
        let s2 = vm.advance(None).unwrap().clone();
        assert_eq!(s2.text, "Second line");
        assert_eq!(s2.history.len(), 2);

        // CallHist into FormatHistory-mapped `histbox`.
        let s3 = vm.advance(None).unwrap().clone();
        assert!(s3.backlog_request.is_none());
        let hist_layer = s3
            .message_layers
            .as_ref()
            .unwrap()
            .iter()
            .find(|layer| layer.name == "histbox")
            .expect("histbox populated by CallHist");
        assert!(hist_layer.visible);
        assert_eq!(hist_layer.text, "Alice\nFirst line\n\nSecond line");

        // CallHist targeting a non-existent box emits a one-shot host backlog_request.
        let s4 = vm.advance(None).unwrap().clone();
        let req = s4
            .backlog_request
            .as_ref()
            .expect("host backlog modal requested");
        assert!(req.cut_break);

        // Next advance runs ClearHistory and jumps back to `start` (looped == 0):
        // history is empty, and line 4 is now marked `is_read == true`!
        let s5 = vm.advance(None).unwrap().clone();
        assert!(s5.backlog_request.is_none());
        assert!(s5.is_read, "revisiting line 4 must report is_read == true");
        assert_eq!(s5.history.len(), 1, "ClearHistory cleared previous entries");

        // Advance through and run ClrRead on loop 1.
        vm.variables.assign("looped".into(), Value::Int(1)).unwrap();
        let _ = vm.advance(None).unwrap(); // page 2
        let _ = vm.advance(None).unwrap(); // wait 1
        let _ = vm.advance(None).unwrap(); // wait 2
        let s_after_clr = vm.advance(None).unwrap().clone();
        assert!(
            !s_after_clr.is_read,
            "ClrRead must clear read_positions before revisiting line 4"
        );
    }

    #[test]
    fn property_motion_interpolates_intermediate_frames_with_easing() {
        let mut vm = program_vm(vec![
            Command::Box(BTreeMap::from([
                (1, string("lin")),
                (4, number(0)),
                (5, number(0)),
                (6, number(20)),
                (7, number(20)),
                (9, number(0x0000ff)),
            ])),
            Command::Box(BTreeMap::from([
                (1, string("ease_in")),
                (4, number(0)),
                (5, number(30)),
                (6, number(20)),
                (7, number(20)),
                (9, number(0x00ff00)),
            ])),
            Command::Box(BTreeMap::from([
                (1, string("ease_out")),
                (4, number(0)),
                (5, number(60)),
                (6, number(20)),
                (7, number(20)),
                (9, number(0xff0000)),
            ])),
            Command::PropertyMotion {
                name: string("m_lin"),
                target: string("lin"),
                property: number(3), // PR_LEFT (0-based 3 -> index 4)
                value: number(100),
                time: number(300),
                move_type: number(0), // linear
                paused: number(0),
            },
            Command::PropertyMotion {
                name: string("m_in"),
                target: string("ease_in"),
                property: number(3),
                value: number(100),
                time: number(300),
                move_type: number(1), // ease-in quadratic
                paused: number(0),
            },
            Command::PropertyMotion {
                name: string("m_out"),
                target: string("ease_out"),
                property: number(3),
                value: number(100),
                time: number(300),
                move_type: number(2), // ease-out quadratic
                paused: number(0),
            },
            wait_for(function(0x13, vec![Value::Str("m_lin".into())]), 0),
            Command::Terminate,
        ]);

        let scene = vm.advance(None).unwrap();
        assert_eq!(
            scene
                .timed_frames
                .iter()
                .map(|frame| frame.duration_ms)
                .sum::<u32>(),
            300
        );
        assert!(
            scene.timed_frames.len() >= 4,
            "expected continuous intermediate frames, got {}",
            scene.timed_frames.len()
        );
        let mid = &scene.timed_frames[scene.timed_frames.len() / 2];
        let left_lin = mid.image_layers[0].left;
        let left_in = mid.image_layers[1].left;
        let left_out = mid.image_layers[2].left;
        assert!(left_lin > 0 && left_lin < 100, "midpoint left={left_lin}");
        assert!(
            left_in < left_lin && left_lin < left_out,
            "easing curve order failed: in={left_in}, lin={left_lin}, out={left_out}"
        );
        // Final scene reaches exact target value.
        assert_eq!(scene.image_layers[0].left, 100);
        assert_eq!(scene.image_layers[1].left, 100);
        assert_eq!(scene.image_layers[2].left, 100);
    }

    #[test]
    fn flip_wipe_and_mask_transitions_emit_transition_descriptors() {
        let mut vm = program_vm(vec![
            Command::Image(BTreeMap::from([
                (1, string("old_bg")),
                (3, string("old.gal")),
            ])),
            Command::Image(BTreeMap::from([
                (1, string("new_bg")),
                (2, string("\x01")),
                (3, string("new.gal")),
            ])),
            Command::Flip {
                wipe: number(4), // horizontal blinds
                time: number(400),
                reverse: number(1),
                act: number(0),
                targets: Vec::new(),
                delete: number(1),
                params: [number(10), number(0)],
                source: string("rules\\blinds.gal"),
                stop_event: number(1),
                difference_only: number(1),
            },
            Command::Terminate,
        ]);

        let scene = vm.advance(None).unwrap();
        assert_eq!(scene.timed_frames.len(), 8);
        assert_eq!(
            scene
                .timed_frames
                .iter()
                .map(|frame| frame.duration_ms)
                .sum::<u32>(),
            400
        );
        let first_tx = scene.timed_frames[0]
            .transition
            .as_ref()
            .expect("wipe transition descriptor attached");
        let last_tx = scene.timed_frames[7]
            .transition
            .as_ref()
            .expect("wipe transition descriptor attached");
        assert_eq!(first_tx.wipe, 4);
        assert!(first_tx.reverse);
        assert_eq!(first_tx.params, [10, 0]);
        assert_eq!(first_tx.mask_source.as_deref(), Some("rules\\blinds.gal"));
        assert!(first_tx.difference_only);
        assert_eq!(first_tx.split_index, 1);
        assert_eq!(first_tx.progress_milli, 0);
        assert_eq!(last_tx.progress_milli, 1000);
        assert!(scene.timed_frames[0].image_layers.len() > first_tx.split_index);
    }

    #[test]
    fn movie_particle_fire_mapimg_and_wave_produce_structured_layers_and_survive_snapshots() {
        let movie_props = BTreeMap::from([
            (1, string("op_movie")),
            (3, string("movie/op.wmv")),
            (4, number(40)),
            (5, number(20)),
            (6, number(720)),
            (7, number(405)),
            (VOLUME, number(800)),
            (PAUSED, number(1)),
            (AUTOSCRAP, number(1)),
        ]);
        let particle_props = BTreeMap::from([
            (1, string("snow")),
            (4, number(0)),
            (5, number(0)),
            (6, number(800)),
            (7, number(600)),
            (9, number(0x00ff_ffff)),
            (PR_COUNT, number(48)),
            (PR_POWER, number(35)),
            (PR_ANGLE, number(110)),
        ]);
        let fire_props = BTreeMap::from([
            (1, string("torch")),
            (4, number(120)),
            (5, number(300)),
            (6, number(96)),
            (7, number(140)),
            (9, number(0x0020_80ff)),
            (PR_POWER, number(75)),
        ]);
        let map_props = BTreeMap::from([
            (1, string("town_map")),
            (3, string("ui/map.gal")),
            (PR_MAPSOURCE, string("ui/map_hit.gal")),
            (4, number(10)),
            (5, number(15)),
        ]);
        let wave_props = BTreeMap::from([
            (1, string("lake")),
            (3, string("bg/water.gal")),
            (4, number(0)),
            (5, number(360)),
            (PR_AMP, number(12)),
            (PR_WAVELEN, number(48)),
        ]);

        let commands = vec![
            Command::Declare {
                name: "is_playing".into(),
                kind: 3,
                initial: number(0),
                scope: 0,
            },
            Command::Movie(movie_props),
            Command::MediaPlay(string("op_movie")),
            Command::GetProperty {
                name: string("op_movie"),
                property: string("PLAYING"),
                result: "is_playing".into(),
            },
            Command::Particle(particle_props),
            Command::Fire(fire_props),
            Command::MapImg(map_props),
            Command::Wave(wave_props),
            Command::Wait {
                condition: Expression(vec![Operation {
                    opcode: 1,
                    destination: String::new(),
                    function: None,
                    args: vec![Operand::Variable("is_playing".into())],
                }]),
                time: number(0),
                stop_event: number(1),
            },
            Command::MovieStop {
                target: string("op_movie"),
                time: number(0),
                wait: number(0),
                stop_event: number(0),
            },
            Command::Terminate,
        ];
        let mut vm = program_vm(commands);
        vm.set_screen_size(800, 600).unwrap();
        vm.insert_image_size("bg/water.gal", 640, 240).unwrap();

        let scene = vm.advance(None).unwrap().clone();
        assert_eq!(scene.movies.len(), 1);
        assert_eq!(scene.movies[0].name, "op_movie");
        assert_eq!(scene.movies[0].source, "movie/op.wmv");
        assert_eq!((scene.movies[0].width, scene.movies[0].height), (720, 405));
        assert_eq!(scene.movies[0].volume, 80);
        assert!(!scene.movies[0].paused);

        assert!(scene.image_layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Effect { effect, count: 48, angle: 110, .. } if effect == "particle"
        )));
        assert!(scene.image_layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Effect { effect, width: 96, height: 140, power: 75, .. } if effect == "fire"
        )));
        assert!(scene.image_layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Image { source, .. } if source == "ui/map.gal"
        )));
        assert!(scene.image_layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Effect { effect, source: Some(src), width: 640, height: 240, amp: 12, wavelen: 48, .. }
            if effect == "wave" && src == "bg/water.gal"
        )));
        assert!(scene.warnings.is_empty());

        // Snapshot round-trip must preserve Movie, Particle, Fire, MapImg, and Wave objects
        // as well as Effect layer variants (no untagged Image mis-deserialization).
        let snap_bytes = serde_json::to_vec(&vm.snapshot().unwrap()).unwrap();
        let snap: VmSnapshot = serde_json::from_slice(&snap_bytes).unwrap();
        assert!(snap.scene.image_layers.iter().any(|layer| matches!(
            &layer.content,
            LayerContent::Effect { effect, source: Some(src), .. }
            if effect == "wave" && src == "bg/water.gal"
        )));

        let entry = vm.frame.path.clone();
        let mut restored = Vm::new(&entry).unwrap();
        restored.set_screen_size(800, 600).unwrap();
        restored.insert_image_size("bg/water.gal", 640, 240).unwrap();
        let original = vm.program(&entry).unwrap();
        restored.scripts.insert(entry, Script::Loaded(original));
        let restored_scene = restored.restore_snapshot(snap).unwrap();
        assert_eq!(restored_scene.movies.len(), 1);

        // Advancing past the parked movie wait auto-scraps the non-looping movie and finishes.
        let done = restored.advance(None).unwrap();
        assert!(done.finished);
        assert!(done.movies.is_empty());
    }
}

#[cfg(test)]
mod transition_tests {
    use super::*;

    fn layer(source: &str, opacity: u8, clip: Option<[i32; 4]>) -> ImageLayer {
        ImageLayer {
            left: 0,
            top: 0,
            opacity,
            clip,
            content: LayerContent::Image {
                source: source.to_owned(),
                frame: None,
                frames: None,
            },
        }
    }

    fn opacity_of(frame: &TransitionFrame, source: &str) -> Option<u8> {
        frame
            .image_layers
            .iter()
            .find(|layer| matches!(&layer.content, LayerContent::Image { source: s, .. } if s == source))
            .map(|layer| layer.opacity)
    }

    #[test]
    fn crossfade_duration_frame_count_and_opacity_endpoints() {
        let old = [layer("old-layer.gal", 200, Some([1, 2, 3, 4]))];
        let new = [layer("new-layer.gal", 100, None)];
        for (duration, expected_count) in [(500, 10), (100, 2), (4000, 16), (40, 2), (51, 2)] {
            let frames =
                transition_frames(Some("old-bg.gal"), &old, Some("new-bg.gal"), &new, duration);
            assert_eq!(frames.len() as u32, expected_count);
            assert_eq!(frames.iter().map(|f| f.duration_ms).sum::<u32>(), duration);
            assert!(frames.iter().all(|frame| frame.duration_ms > 0));
            let first = &frames[0];
            let last = frames.last().unwrap();
            assert_eq!(opacity_of(first, "old-bg.gal"), Some(255));
            assert_eq!(opacity_of(first, "new-bg.gal"), Some(0));
            assert_eq!(opacity_of(first, "old-layer.gal"), Some(200));
            assert_eq!(opacity_of(first, "new-layer.gal"), Some(0));
            assert_eq!(opacity_of(last, "old-bg.gal"), Some(255));
            assert_eq!(opacity_of(last, "new-bg.gal"), Some(255));
            assert_eq!(opacity_of(last, "old-layer.gal"), Some(0));
            assert_eq!(opacity_of(last, "new-layer.gal"), Some(100));
            assert_eq!(first.image_layers[2].clip, Some([1, 2, 3, 4]));
            assert!(first.image_layers.iter().all(|layer| layer.left == 0));
        }
    }

    #[test]
    fn crossfade_opacity_is_monotonic() {
        let frames = transition_frames(None, &[], Some("bg.gal"), &[], 500);
        let opacity: Vec<u8> = frames
            .iter()
            .map(|frame| opacity_of(frame, "bg.gal").unwrap())
            .collect();
        assert!(opacity.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!((opacity[0], *opacity.last().unwrap()), (0, 255));
    }

    #[test]
    fn wipe_zero_and_zero_duration_keep_the_instant_behavior() {
        assert!(!crossfade_requested(0, 500));
        assert!(!crossfade_requested(1, 0));
        assert!(crossfade_requested(1, 500));
        assert!(crossfade_requested(999, 500));
    }

    #[test]
    fn system_clock_variables_are_initialized() {
        let vm = Vm::new("start.lsb").unwrap();
        let year = vm.variables.read("@Year").unwrap().integer().unwrap();
        let month = vm.variables.read("@Month").unwrap().integer().unwrap();
        let day = vm.variables.read("@Day").unwrap().integer().unwrap();
        assert!((1970..=9999).contains(&year));
        assert!((1..=12).contains(&month));
        assert!((1..=31).contains(&day));
    }

    #[test]
    fn unknown_expression_functions_degrade_to_empty_values() {
        use super::expression::{Operand, Operation};
        let expression = Expression(vec![Operation {
            opcode: 0x0b,
            destination: String::new(),
            function: Some(0x43),
            args: vec![Operand::Literal(Value::Int(1))],
        }]);
        let mut vm = Vm::new("start.lsb").unwrap();
        assert!(matches!(vm.eval(&expression).unwrap(), Value::Empty));
        assert!(vm
            .warnings
            .iter()
            .any(|warning| warning.contains("0x43")));
    }

    #[test]
    fn anonymous_components_receive_deterministic_internal_names() {
        let mut vm = Vm::new("start.lsb").unwrap();
        let props = BTreeMap::new();
        let first = vm.make_object(ObjectKind::Caption, &props).unwrap();
        assert!(first.starts_with('\x02'));
        assert!(vm.objects.contains_key(&first));
        // Anonymous captions must not replace the project title.
        assert_eq!(vm.scene.title, None);
        let second = vm.make_object(ObjectKind::Caption, &props).unwrap();
        assert_ne!(first, second);
        assert!(second.starts_with('\x02'));
    }

    #[test]
    fn rename_object_list_compo_filter_and_event_loop_clickables() {
        let mut vm = Vm::new("start.lsb").unwrap();
        // Test rename_object updates key and child parent reference.
        vm.insert_object(
            "bg_old".into(),
            ObjectKind::Image,
            BTreeMap::from([(3, Value::Str("bg.gal".into())), (0x30, Value::Flag(true))]),
        )
        .unwrap();
        vm.insert_object(
            "child".into(),
            ObjectKind::Box,
            BTreeMap::from([(2, Value::Str("bg_old".into())), (0x30, Value::Flag(true))]),
        )
        .unwrap();
        vm.rename_object("bg_old", "bg_new".into());
        assert!(!vm.objects.contains_key("bg_old"));
        assert!(vm.objects.contains_key("bg_new"));
        assert_eq!(vm.objects["child"].parent(), "bg_new");

        // Test compo_matches_type filters Sound(17) vs Image(8) vs Box(2) vs Message(1).
        assert!(compo_matches_type(ObjectKind::Sound, 17));
        assert!(!compo_matches_type(ObjectKind::Message, 17));
        assert!(!compo_matches_type(ObjectKind::Box, 4));
        assert!(compo_matches_type(ObjectKind::Movie, 4));
        assert!(compo_matches_type(ObjectKind::Image, 8));
        assert!(compo_matches_type(ObjectKind::Caption, 9));

        // Test PR_ONMOUSEIN fallback + PR_IGNOREMOUSE gating + PR_ONLBTNUP priority.
        vm.insert_object(
            "hover_node".into(),
            ObjectKind::Box,
            BTreeMap::from([
                (0x30, Value::Flag(true)),
                (IGNORE_MOUSE, Value::Int(0)),
                (ON_MOUSE_IN, Value::Str("start.lsb:on_hover".into())),
            ]),
        )
        .unwrap();
        vm.insert_object(
            "disabled_btn".into(),
            ObjectKind::Image,
            BTreeMap::from([
                (0x30, Value::Flag(true)),
                (IGNORE_MOUSE, Value::Int(1)),
                (ON_LBTN_UP, Value::Str("start.lsb:on_disabled".into())),
            ]),
        )
        .unwrap();
        assert!(vm.present_clickables());
        assert_eq!(vm.scene.choices, vec!["hover_node".to_owned()]);

        // Adding a direct PR_ONLBTNUP Image button supersedes the hover fallback and populates choice_images.
        vm.insert_object(
            "agree_btn".into(),
            ObjectKind::Image,
            BTreeMap::from([
                (3, Value::Str("agree.gal".into())),
                (4, Value::Int(100)),
                (5, Value::Int(200)),
                (0x30, Value::Flag(true)),
                (IGNORE_MOUSE, Value::Int(0)),
                (ON_LBTN_UP, Value::Str("start.lsb:on_agree".into())),
            ]),
        )
        .unwrap();
        assert!(vm.present_clickables());
        assert_eq!(vm.scene.choices, vec!["agree_btn".to_owned()]);
        assert_eq!(vm.scene.choice_images.len(), 1);
        assert_eq!(vm.scene.choice_images[0].source, "agree.gal");
        assert_eq!(vm.scene.choice_images[0].left, 100);
        assert_eq!(vm.scene.choice_images[0].top, 200);
    }
}
