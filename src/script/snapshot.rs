//! Serializable VM runtime snapshot for lossless save/reload beyond the
//! legacy 4096-step input-replay limit.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

use serde::{Deserialize, Serialize};

use super::{
    audio::{Audio, AudioSnapshot},
    binary::Command,
    database::{Database, DatabaseSnapshot},
    expression::{ValueSnapshot, Variables, VariablesSnapshot},
    fail, EventOrigin, Frame, HistoryEntry, MenuInput, MessageSpan, Motion, Object, ObjectKind,
    PresentedButton, PresentedTextInput, Scene, ScriptError, TextLinkTarget, TextRun, Vm,
    CALL_LIMIT, OBJECT_LIMIT, WARNING_LIMIT,
};
use crate::{archive::key, menu::MenuButton};

/// Format version of [`VmSnapshot`].
pub const SNAPSHOT_VERSION: u32 = 1;

/// Compiled resume destination attached to a snapshot created by `GameSave (0x26)`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeTarget {
    /// Target script path (empty means the current script frame).
    #[serde(default)]
    pub page: String,
    /// Target label ID or instruction line (0 means script start when `page` is set).
    #[serde(default)]
    pub label: u32,
}

/// Complete serializable runtime state of a [`Vm`].
///
/// Static archive tables (compiled scripts, preview menus, image dimensions,
/// text resources, project metadata) are loaded from `game.dat` and excluded
/// from the snapshot so saves stay compact and bound to the game archive.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VmSnapshot {
    pub version: u32,
    #[serde(default)]
    database: DatabaseSnapshot,
    #[serde(default)]
    history_limits: BTreeMap<String, i32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    history_formats: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    history: Vec<HistoryEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_history_speaker: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pending_history_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pending_history_spans: Vec<MessageSpan>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    read_positions: BTreeSet<(String, u32)>,
    frame: FrameSnapshot,
    #[serde(default)]
    calls: Vec<CallFrameSnapshot>,
    variables: VariablesSnapshot,
    #[serde(default)]
    objects: BTreeMap<String, ObjectSnapshot>,
    #[serde(default)]
    audio: AudioSnapshot,
    pub scene: Scene,
    #[serde(default)]
    menus: BTreeMap<String, MenuInputSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presented_menu: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presented_text_input: Option<PresentedTextInputSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    presented_buttons: Option<Vec<PresentedButtonSnapshot>>,
    #[serde(default)]
    parked_at_wait: bool,
    #[serde(default)]
    idle_event_loop: bool,
    #[serde(default)]
    timers: BTreeMap<String, u64>,
    #[serde(default)]
    motions: BTreeMap<String, MotionSnapshot>,
    #[serde(default)]
    clock_ms: u64,
    #[serde(default = "default_random_state")]
    random_state: u32,
    #[serde(default)]
    sequence: usize,
    #[serde(default)]
    warnings: Vec<String>,
    #[serde(default)]
    history_count: i32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    text_links: Vec<TextLinkTarget>,
    #[serde(default)]
    input_pending: bool,
    #[serde(default)]
    started: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle_poll: Option<(String, usize, u32)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_target: Option<ResumeTarget>,
}

fn default_random_state() -> u32 {
    1
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct FrameSnapshot {
    path: String,
    pc: usize,
    #[serde(default)]
    result: String,
    #[serde(default)]
    args: Vec<ValueSnapshot>,
    #[serde(default)]
    branches: Vec<(u32, bool)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    writing: Option<TextRunSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_callback: Option<(String, String, Vec<ValueSnapshot>)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wait_deadline: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    event_origin: Option<EventOriginSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CallFrameSnapshot {
    frame: FrameSnapshot,
    saved_args: ValueSnapshot,
    saved_arg_count: ValueSnapshot,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TextRunSnapshot {
    command: usize,
    next: usize,
    clear_before: bool,
    wait_at_end: bool,
    target: String,
    wrote: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EventOriginSnapshot {
    TextInput { root: String },
    Choice { name: String, callback: String },
    Slider { name: String },
    Link { target: String, event: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ObjectSnapshot {
    kind: ObjectKindSnapshot,
    sequence: usize,
    #[serde(default)]
    properties: BTreeMap<usize, ValueSnapshot>,
    #[serde(default)]
    message_text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    message_spans: Vec<MessageSpan>,
    #[serde(default)]
    indent_level: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    div_align: Option<String>,
    #[serde(default)]
    div_pad_left: i32,
    #[serde(default)]
    div_pad_right: i32,
    #[serde(default)]
    div_no_height: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ObjectKindSnapshot {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MenuInputSnapshot {
    callback: String,
    auto_scrap: bool,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preview: Option<Vec<MenuButton>>,
    #[serde(default)]
    click: String,
    #[serde(default)]
    hidden: Vec<bool>,
    #[serde(default)]
    disabled: Vec<bool>,
    #[serde(default)]
    checked: Vec<bool>,
    #[serde(default)]
    selected: Vec<bool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PresentedTextInputSnapshot {
    root: String,
    #[serde(default)]
    fields: Vec<String>,
    submit: (String, String),
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cancel: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PresentedButtonSnapshot {
    name: String,
    label: String,
    callback: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct MotionSnapshot {
    target: String,
    property: usize,
    #[serde(default)]
    start_value: ValueSnapshot,
    value: ValueSnapshot,
    #[serde(default)]
    start_ms: u64,
    deadline: u64,
    #[serde(default)]
    move_type: i32,
}

impl From<ObjectKind> for ObjectKindSnapshot {
    fn from(kind: ObjectKind) -> Self {
        match kind {
            ObjectKind::Box => Self::Box,
            ObjectKind::Image => Self::Image,
            ObjectKind::Message => Self::Message,
            ObjectKind::Caption => Self::Caption,
            ObjectKind::CgCaption => Self::CgCaption,
            ObjectKind::Button => Self::Button,
            ObjectKind::Edit => Self::Edit,
            ObjectKind::Tile => Self::Tile,
            ObjectKind::Menu => Self::Menu,
            ObjectKind::Cinema => Self::Cinema,
            ObjectKind::Movie => Self::Movie,
            ObjectKind::Particle => Self::Particle,
            ObjectKind::Fire => Self::Fire,
            ObjectKind::MapImg => Self::MapImg,
            ObjectKind::Wave => Self::Wave,
            ObjectKind::Sound => Self::Sound,
            ObjectKind::Timer => Self::Timer,
            ObjectKind::Motion => Self::Motion,
            ObjectKind::Slider => Self::Slider,
            ObjectKind::Gauge => Self::Gauge,
            ObjectKind::Scrollbar => Self::Scrollbar,
            ObjectKind::Memo => Self::Memo,
            ObjectKind::Cabinet => Self::Cabinet,
        }
    }
}

impl From<ObjectKindSnapshot> for ObjectKind {
    fn from(kind: ObjectKindSnapshot) -> Self {
        match kind {
            ObjectKindSnapshot::Box => Self::Box,
            ObjectKindSnapshot::Image => Self::Image,
            ObjectKindSnapshot::Message => Self::Message,
            ObjectKindSnapshot::Caption => Self::Caption,
            ObjectKindSnapshot::CgCaption => Self::CgCaption,
            ObjectKindSnapshot::Button => Self::Button,
            ObjectKindSnapshot::Edit => Self::Edit,
            ObjectKindSnapshot::Tile => Self::Tile,
            ObjectKindSnapshot::Menu => Self::Menu,
            ObjectKindSnapshot::Cinema => Self::Cinema,
            ObjectKindSnapshot::Movie => Self::Movie,
            ObjectKindSnapshot::Particle => Self::Particle,
            ObjectKindSnapshot::Fire => Self::Fire,
            ObjectKindSnapshot::MapImg => Self::MapImg,
            ObjectKindSnapshot::Wave => Self::Wave,
            ObjectKindSnapshot::Sound => Self::Sound,
            ObjectKindSnapshot::Timer => Self::Timer,
            ObjectKindSnapshot::Motion => Self::Motion,
            ObjectKindSnapshot::Slider => Self::Slider,
            ObjectKindSnapshot::Gauge => Self::Gauge,
            ObjectKindSnapshot::Scrollbar => Self::Scrollbar,
            ObjectKindSnapshot::Memo => Self::Memo,
            ObjectKindSnapshot::Cabinet => Self::Cabinet,
        }
    }
}

impl FrameSnapshot {
    fn from_frame(frame: &Frame) -> Self {
        Self {
            path: frame.path.clone(),
            pc: frame.pc,
            result: frame.result.clone(),
            args: frame.args.iter().map(ValueSnapshot::from_value).collect(),
            branches: frame.branches.clone(),
            writing: frame.writing.as_ref().map(|run| TextRunSnapshot {
                command: run.command,
                next: run.next,
                clear_before: run.clear_before,
                wait_at_end: run.wait_at_end,
                target: run.target.clone(),
                wrote: run.wrote,
            }),
            pending_callback: frame
                .pending_callback
                .as_ref()
                .map(|(callback, sender, args)| {
                    (
                        callback.clone(),
                        sender.clone(),
                        args.iter().map(ValueSnapshot::from_value).collect(),
                    )
                }),
            wait_deadline: frame.wait_deadline,
            event_origin: frame.event_origin.as_ref().map(|origin| match origin {
                EventOrigin::TextInput { root } => {
                    EventOriginSnapshot::TextInput { root: root.clone() }
                }
                EventOrigin::Choice { name, callback } => EventOriginSnapshot::Choice {
                    name: name.clone(),
                    callback: callback.clone(),
                },
                EventOrigin::Slider { name } => {
                    EventOriginSnapshot::Slider { name: name.clone() }
                }
                EventOrigin::Link { target, event } => EventOriginSnapshot::Link {
                    target: target.clone(),
                    event: event.clone(),
                },
            }),
        }
    }

    fn into_frame(self) -> Result<Frame, ScriptError> {
        let mut args = Vec::with_capacity(self.args.len());
        for value in self.args {
            args.push(value.into_value()?);
        }
        let pending_callback = match self.pending_callback {
            Some((callback, sender, raw_args)) => {
                let mut values = Vec::with_capacity(raw_args.len());
                for value in raw_args {
                    values.push(value.into_value()?);
                }
                Some((callback, sender, values))
            }
            None => None,
        };
        Ok(Frame {
            path: self.path,
            pc: self.pc,
            result: self.result,
            args: Arc::new(args),
            branches: self.branches,
            writing: self.writing.map(|run| TextRun {
                command: run.command,
                next: run.next,
                clear_before: run.clear_before,
                wait_at_end: run.wait_at_end,
                target: run.target,
                wrote: run.wrote,
            }),
            pending_callback,
            wait_deadline: self.wait_deadline,
            event_origin: self.event_origin.map(|origin| match origin {
                EventOriginSnapshot::TextInput { root } => EventOrigin::TextInput { root },
                EventOriginSnapshot::Choice { name, callback } => {
                    EventOrigin::Choice { name, callback }
                }
                EventOriginSnapshot::Slider { name } => EventOrigin::Slider { name },
                EventOriginSnapshot::Link { target, event } => EventOrigin::Link { target, event },
            }),
        })
    }
}

impl Vm {
    /// Captures the full runtime state of the VM as a serializable snapshot.
    pub fn snapshot(&self) -> Result<VmSnapshot, ScriptError> {
        self.snapshot_with_resume(None)
    }

    /// Captures the VM state with an optional `GameSave (0x26)` resume target.
    pub(super) fn snapshot_with_resume(
        &self,
        resume_target: Option<ResumeTarget>,
    ) -> Result<VmSnapshot, ScriptError> {
        if self.failed {
            return Err(fail("cannot snapshot a failed VM"));
        }
        let mut scene = self.scene.clone();
        // Host-side one-shot requests are consumed when yielded and must not
        // re-fire when restoring a snapshot.
        scene.captures.clear();
        scene.file_copies.clear();
        scene.save_requests.clear();
        scene.load_requests.clear();
        scene.backlog_request = None;
        let objects = self
            .objects
            .iter()
            .map(|(name, object)| {
                let properties = object
                    .properties
                    .iter()
                    .map(|(&index, value)| (index, ValueSnapshot::from_value(value)))
                    .collect();
                (
                    name.clone(),
                    ObjectSnapshot {
                        kind: object.kind.into(),
                        sequence: object.sequence,
                        properties,
                        message_text: object.message_text.clone(),
                        message_spans: object.message_spans.clone(),
                        indent_level: object.indent_level,
                        div_align: object.div_align.clone(),
                        div_pad_left: object.div_pad_left,
                        div_pad_right: object.div_pad_right,
                        div_no_height: object.div_no_height,
                    },
                )
            })
            .collect();
        let menus = self
            .menus
            .iter()
            .map(|(name, menu)| {
                (
                    name.clone(),
                    MenuInputSnapshot {
                        callback: menu.callback.clone(),
                        auto_scrap: menu.auto_scrap,
                        choices: menu.choices.clone(),
                        preview: menu.preview.as_ref().map(|buttons| (**buttons).clone()),
                        click: menu.click.clone(),
                        hidden: menu.hidden.clone(),
                        disabled: menu.disabled.clone(),
                        checked: menu.checked.clone(),
                        selected: menu.selected.clone(),
                    },
                )
            })
            .collect();
        let motions = self
            .motions
            .iter()
            .map(|(name, motion)| {
                (
                    name.clone(),
                    MotionSnapshot {
                        target: motion.target.clone(),
                        property: motion.property,
                        start_value: ValueSnapshot::from_value(&motion.start_value),
                        value: ValueSnapshot::from_value(&motion.value),
                        start_ms: motion.start_ms,
                        deadline: motion.deadline,
                        move_type: motion.move_type,
                    },
                )
            })
            .collect();
        let calls = self
            .calls
            .iter()
            .map(|(frame, saved_args, saved_arg_count)| CallFrameSnapshot {
                frame: FrameSnapshot::from_frame(frame),
                saved_args: ValueSnapshot::from_value(saved_args),
                saved_arg_count: ValueSnapshot::from_value(saved_arg_count),
            })
            .collect();
        let presented_text_input =
            self.presented_text_input
                .as_ref()
                .map(|input| PresentedTextInputSnapshot {
                    root: input.root.clone(),
                    fields: input.fields.clone(),
                    submit: input.submit.clone(),
                    cancel: input.cancel.clone(),
                });
        let presented_buttons = self.presented_buttons.as_ref().map(|buttons| {
            buttons
                .iter()
                .map(|button| PresentedButtonSnapshot {
                    name: button.name.clone(),
                    label: button.label.clone(),
                    callback: button.callback.clone(),
                })
                .collect()
        });
        Ok(VmSnapshot {
            version: SNAPSHOT_VERSION,
            database: self.database.snapshot(),
            history_limits: self
                .history_limits
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            history_formats: self.history_formats.clone(),
            history: self.history.clone(),
            pending_history_speaker: self.pending_history_speaker.clone(),
            pending_history_text: self.pending_history_text.clone(),
            pending_history_spans: self.pending_history_spans.clone(),
            read_positions: self.read_positions.clone(),
            frame: FrameSnapshot::from_frame(&self.frame),
            calls,
            variables: self.variables.snapshot(),
            objects,
            audio: self.audio.snapshot(),
            scene,
            menus,
            presented_menu: self.presented_menu.clone(),
            presented_text_input,
            presented_buttons,
            parked_at_wait: self.parked_at_wait,
            idle_event_loop: self.idle_event_loop,
            timers: self.timers.iter().map(|(k, v)| (k.clone(), *v)).collect(),
            motions,
            clock_ms: self.clock_ms,
            random_state: self.random_state,
            sequence: self.sequence,
            warnings: self.warnings.clone(),
            history_count: self.history_count,
            text_links: self.text_links.clone(),
            input_pending: self.input_pending,
            started: self.started,
            idle_poll: self.idle_poll.clone(),
            resume_target,
        })
    }

    /// Restores the VM state from a [`VmSnapshot`].
    ///
    /// When `snapshot.resume_target` is present (recorded by `GameSave (0x26)`),
    /// execution jumps to that `page:label` with the restored variables/objects
    /// and advances to the destination scene.
    pub fn restore_snapshot(&mut self, snapshot: VmSnapshot) -> Result<&Scene, ScriptError> {
        if snapshot.version != SNAPSHOT_VERSION {
            return Err(fail(format!(
                "unsupported snapshot version {}",
                snapshot.version
            )));
        }
        if snapshot.calls.len() > CALL_LIMIT {
            return Err(fail("snapshot call stack exceeds limit"));
        }
        if snapshot.objects.len() > OBJECT_LIMIT * 2 {
            return Err(fail("snapshot object count exceeds limit"));
        }
        if snapshot.warnings.len() > WARNING_LIMIT {
            return Err(fail("snapshot warning count exceeds limit"));
        }

        // Validate and decode everything before mutating `self` so a corrupt
        // snapshot never leaves the live VM partially overwritten.
        let frame = snapshot.frame.into_frame()?;
        let frame_program = self.program(&frame.path)?;
        if frame.pc > frame_program.instructions.len() {
            return Err(fail(format!(
                "snapshot program counter out of bounds for {:?}",
                frame.path
            )));
        }

        let mut calls = Vec::with_capacity(snapshot.calls.len());
        for entry in snapshot.calls {
            let call_frame = entry.frame.into_frame()?;
            let call_program = self.program(&call_frame.path)?;
            if call_frame.pc > call_program.instructions.len() {
                return Err(fail(format!(
                    "snapshot call frame counter out of bounds for {:?}",
                    call_frame.path
                )));
            }
            calls.push((
                call_frame,
                entry.saved_args.into_value()?,
                entry.saved_arg_count.into_value()?,
            ));
        }

        let database = Database::restore(snapshot.database)?;
        let variables = Variables::restore(snapshot.variables)?;
        let audio = Audio::restore(snapshot.audio);

        let mut objects = HashMap::with_capacity(snapshot.objects.len());
        for (name, obj) in snapshot.objects {
            let mut properties = BTreeMap::new();
            for (index, value) in obj.properties {
                properties.insert(index, value.into_value()?);
            }
            objects.insert(
                name,
                Object {
                    kind: obj.kind.into(),
                    sequence: obj.sequence,
                    properties,
                    message_text: obj.message_text,
                    message_spans: obj.message_spans,
                    indent_level: obj.indent_level,
                    div_align: obj.div_align,
                    div_pad_left: obj.div_pad_left,
                    div_pad_right: obj.div_pad_right,
                    div_no_height: obj.div_no_height,
                },
            );
        }

        let mut menus = HashMap::with_capacity(snapshot.menus.len());
        for (name, menu) in snapshot.menus {
            menus.insert(
                name,
                {
                    let choice_count = menu.choices.len();
                    let mut selected = menu.selected;
                    selected.resize(choice_count, false);
                    MenuInput {
                        callback: menu.callback,
                        auto_scrap: menu.auto_scrap,
                        choices: menu.choices,
                        preview: menu.preview.map(Arc::new),
                        click: menu.click,
                        hidden: menu.hidden,
                        disabled: menu.disabled,
                        checked: menu.checked,
                        selected,
                    }
                },
            );
        }

        let mut motions = HashMap::with_capacity(snapshot.motions.len());
        for (name, motion) in snapshot.motions {
            motions.insert(
                name,
                Motion {
                    target: motion.target,
                    property: motion.property,
                    start_value: motion.start_value.into_value()?,
                    value: motion.value.into_value()?,
                    start_ms: motion.start_ms,
                    deadline: motion.deadline,
                    move_type: motion.move_type,
                },
            );
        }

        let resume_destination = if let Some(target) = snapshot.resume_target {
            let target_path = if target.page.is_empty() {
                frame.path.clone()
            } else {
                key(&target.page).map_err(fail)?
            };
            let program = self.program(&target_path)?;
            let pc = resolve_target_pc(&program, &target_path, target.label)?;
            Some((target_path, pc))
        } else {
            None
        };

        // Commit validated state.
        let mut scene = snapshot.scene;
        scene.captures.clear();
        scene.file_copies.clear();
        scene.save_requests.clear();
        scene.load_requests.clear();
        scene.backlog_request = None;
        self.database = database;
        self.history_limits = snapshot.history_limits.into_iter().collect();
        self.history_formats = snapshot.history_formats;
        self.history = snapshot.history;
        self.pending_history_speaker = snapshot.pending_history_speaker;
        self.pending_history_text = snapshot.pending_history_text;
        self.pending_history_spans = snapshot.pending_history_spans;
        self.pending_backlog = None;
        self.read_positions = snapshot.read_positions;
        self.frame = frame;
        self.calls = calls;
        self.variables = variables;
        self.objects = objects;
        self.audio = audio;
        self.scene = scene;
        self.menus = menus;
        self.presented_menu = snapshot.presented_menu;
        self.presented_text_input = snapshot.presented_text_input.map(|input| {
            PresentedTextInput {
                root: input.root,
                fields: input.fields,
                submit: input.submit,
                cancel: input.cancel,
            }
        });
        self.presented_buttons = snapshot.presented_buttons.map(|buttons| {
            buttons
                .into_iter()
                .map(|button| PresentedButton {
                    name: button.name,
                    label: button.label,
                    callback: button.callback,
                })
                .collect()
        });
        self.parked_at_wait = snapshot.parked_at_wait;
        self.idle_event_loop = snapshot.idle_event_loop;
        self.timers = snapshot.timers.into_iter().collect();
        self.motions = motions;
        self.clock_ms = snapshot.clock_ms;
        self.random_state = snapshot.random_state;
        self.sequence = snapshot.sequence;
        self.warnings = snapshot.warnings;
        self.pending_captures.clear();
        self.pending_copies.clear();
        self.pending_saves.clear();
        self.pending_loads.clear();
        self.pending_save_snapshots.clear();
        self.history_count = snapshot.history_count;
        self.text_links = snapshot.text_links;
        self.input_pending = snapshot.input_pending;
        self.started = snapshot.started;
        self.idle_poll = snapshot.idle_poll;
        self.failed = false;

        if let Some((target_path, pc)) = resume_destination {
            self.calls.clear();
            self.variables.clear_frames();
            self.presented_menu = None;
            self.presented_text_input = None;
            self.presented_buttons = None;
            self.parked_at_wait = false;
            self.idle_event_loop = false;
            self.idle_poll = None;
            self.input_pending = false;
            self.scene.choices.clear();
            self.scene.choice_images.clear();
            self.scene.choice_menu = None;
            self.scene.text_input = None;
            self.scene.timed_frames.clear();
            self.scene.finished = false;
            self.frame = Frame::new(target_path);
            self.frame.pc = pc;
            return self.resume();
        }

        Ok(&self.scene)
    }
}

pub(super) fn resolve_target_pc(
    program: &super::Program,
    path: &str,
    line: u32,
) -> Result<usize, ScriptError> {
    if line == 0 {
        Ok(0)
    } else if program
        .instructions
        .get(line as usize)
        .is_some_and(|item| matches!(item.command, Command::Label(_)))
    {
        Ok(line as usize)
    } else if let Some(&target) = program.labels.get(&line) {
        Ok(target)
    } else if (line as usize) < program.instructions.len() {
        Ok(line as usize)
    } else {
        Err(fail(format!("{path}: missing label at line {line}")))
    }
}
