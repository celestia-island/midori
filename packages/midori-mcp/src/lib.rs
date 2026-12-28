//! The object-level tool surface: ten verbs over a scene document, and one
//! that photographs it.
//!
//! A model that can read a scene can describe it; a model that can *change* it
//! needs a different thing — a small, closed set of verbs with typed arguments,
//! a revision to write against, and a history that can be undone. This crate is
//! that surface, and it is deliberately not a renderer: it works on the
//! document, so an agent can open a scene, change one object, and be told
//! exactly what it changed.
//!
//! The ten verbs are the ones the engine's design settled on:
//!
//! | verb | what it does |
//! |---|---|
//! | `scene.describe` | the scene's id, revision, digest, cameras and object count |
//! | `object.get` | one object, by id |
//! | `object.query` | objects filtered by id, kind and one config field |
//! | `scene.diff` | what changed between two revisions |
//! | `object.spawn` | a node from a kind, a config and a transform |
//! | `object.update` | a patch to one object, against an expected revision |
//! | `scene.validate` | the document checked — the envelope, and the plugins when they are wired in |
//! | `object.destroy` | a tombstone, but only with a confirmation |
//! | `scene.transaction` | several operations, all or none, one revision |
//! | `scene.history` | list, undo, redo — one revision at a time |
//!
//! `scene.shot` stands beside them. It changes nothing and needs no
//! revision; what it needs is a renderer, and this crate still works on
//! documents alone — the picture comes from whoever opened the scene, which
//! wires a [`ShotShooter`]. Without one the verb refuses rather than
//! pretends.
//!
//! Four rules make it safe to hand to a model:
//!
//! - **Every write names the revision it expects.** A stale write is refused
//!   and changes nothing, so two writers cannot silently overwrite each other.
//! - **A patch may only touch what is paintable.** `id`, `kind` and `children`
//!   are structure; a config key the object does not already have is refused,
//!   so a plugin's configuration cannot be invented from outside.
//! - **A write may not leave the scene worse than it is.** Anything that would
//!   be wrong with the document after the write and is not wrong with it now —
//!   an id or a kind that breaks the envelope, a value a plugin refuses, a
//!   position that is not finite — refuses the write. Without this rule one bad
//!   write blanks the window: a document that breaks an envelope rule is not
//!   mounted at all, node by node. What a plugin would refuse only the plugins
//!   know, so that half arrives through [`SceneState::checked_by`]; until it
//!   does, the envelope rules are the whole gate.
//! - **Refusals do not consume a revision.** What an agent is told it changed
//!   is exactly what a replay of that revision reproduces.
//!
//! `binding.attach` from the engine's design is not here: it needs a data
//! source to attach to, and the engine has none yet. Rather than ship a verb
//! that does nothing, the tenth verb is `scene.validate`.
//!
//! The verbs say nothing about how they are reached. That is [`wire`]: the
//! protocol adapter they are served over, and the one place that knows what a
//! request has to carry and what a result has to look like.

#![forbid(unsafe_code)]

pub mod wire;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use midori_plugin::midori_scene::TransformSpec;
use midori_plugin::{SceneDocument, SceneIssue, SceneNode};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The digest algorithm's name, so a caller can tell what a digest means.
pub const DIGEST_ALGORITHM: &str = "sha256";

/// The Model Context Protocol revision this surface is written against.
///
/// The protocol is followed at its newest revision rather than pinned to a
/// convenient older one, and the revision lives here — one place — so that
/// moving to a newer one is a change of this line and a check of what the
/// changelog says moved.
///
/// `2026-07-28` is the current revision, and it made the protocol stateless:
/// there is no `initialize` handshake, every request carries its protocol
/// version and the client's capabilities in `_meta`, a server answers
/// `server/discover`, every result carries `resultType`, list results carry
/// `ttlMs` and `cacheScope`, and `ping` and protocol sessions are gone. A
/// serve-time adapter is therefore thin: these verbs are transport-agnostic
/// and say nothing about frames, sessions or handshakes, which is why the
/// revision can move without touching them.
///
/// Two consequences for whoever serves these verbs: a destructive verb's
/// confirmation belongs in the protocol's two-pass `input_required` flow
/// rather than in a magic string argument, and a version mismatch is answered
/// with the protocol's own version error, not with one of these. Both are
/// [`wire`]'s, and [`wire`] was written against the specification's own text
/// (field names, codes and result shapes read from `modelcontextprotocol.io`,
/// not from a summary of it).
pub const PROTOCOL_REVISION: &str = "2026-07-28";

/// How this server names itself in a result: the protocol's `Implementation`.
pub fn server_info() -> Value {
    json!({
        "name": "midori",
        "version": env!("CARGO_PKG_VERSION"),
    })
}

/// What may be told to a tool, over the wire.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DescribeArgs {}

/// Naming one object.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetArgs {
    /// The object's id.
    pub id: String,
}

/// A filter over the scene's objects.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct QueryArgs {
    /// Only this object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Only objects of this kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Only objects whose config has this key equal to this value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_key: Option<String>,
    /// The value `config_key` must equal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_value: Option<Value>,
    /// At most this many objects; 50 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// What changed between two revisions.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DiffArgs {
    /// The revision to compare from.
    pub from_revision: u64,
    /// The revision to compare to.
    pub to_revision: u64,
}

/// A new object.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnArgs {
    /// The id the new object takes; must be unused.
    pub id: String,
    /// The kind of scene node, which a plugin must own.
    pub kind: String,
    /// The plugin-specific configuration, as the scene document would hold it.
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    /// Where the object sits, for the kinds that are placed. An axis left out
    /// is zero: a new object has no position to keep.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<Position>,
    /// The revision this write expects.
    pub expect_revision: u64,
}

/// A position in world space, every axis given (or zero).
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Position {
    /// Rightwards.
    #[serde(default)]
    pub x: f32,
    /// Upwards.
    #[serde(default)]
    pub y: f32,
    /// Towards the viewer.
    #[serde(default)]
    pub z: f32,
    /// Optional intrinsic x-y-z Euler rotation in radians.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<[f32; 3]>,
    /// Optional non-uniform scale; absent means one on every axis.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f32; 3]>,
}

/// A change to one object.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateArgs {
    /// The object to change.
    pub id: String,
    /// Config keys to set, with their new values. A key the object does not
    /// already have is refused: a plugin's configuration is not invented here.
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    /// Axes to move the object along. An axis left out keeps its value, so
    /// "move it right" is `{"x": 3}` and does not drop the object to the floor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transform: Option<TransformPatch>,
    /// The revision this write expects.
    pub expect_revision: u64,
}

/// Axes to move an object along; an axis left out keeps its value.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransformPatch {
    /// Where to put it along x.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<f32>,
    /// Where to put it along y.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<f32>,
    /// Where to put it along z.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub z: Option<f32>,
    /// New intrinsic x-y-z Euler rotation in radians; absent keeps the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<[f32; 3]>,
    /// New non-uniform scale; absent keeps the old one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<[f32; 3]>,
}

impl TransformPatch {
    /// Whether no axis is named.
    pub fn is_empty(&self) -> bool {
        self.x.is_none()
            && self.y.is_none()
            && self.z.is_none()
            && self.rotate.is_none()
            && self.scale.is_none()
    }

    /// This patch over `current`: the axes it names, and the ones `current`
    /// already had for the rest (zero, for an object that had no position).
    pub fn over(&self, current: Option<TransformSpec>) -> TransformSpec {
        let kept = current.unwrap_or_default();
        TransformSpec {
            x: self.x.unwrap_or(kept.x),
            y: self.y.unwrap_or(kept.y),
            z: self.z.unwrap_or(kept.z),
            rotate: self.rotate.unwrap_or(kept.rotate),
            scale: self.scale.unwrap_or(kept.scale),
        }
    }
}

/// The document, checked.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ValidateArgs {}

/// Removing one object.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DestroyArgs {
    /// The object to remove.
    pub id: String,
    /// The revision this write expects.
    pub expect_revision: u64,
    /// Removal cannot be undone by replaying a document, so it needs the
    /// caller to say so: pass `"confirm"`.
    ///
    /// This is the library's own, explicit semantics. A server that is reached
    /// through a protocol takes the confirmation from the protocol instead and
    /// drops whatever the caller wrote here (see [`wire`]): a string anyone can
    /// write is not a person agreeing.
    #[serde(default)]
    pub confirm_token: String,
}

/// One operation inside a transaction.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Operation {
    /// Which verb: `object.spawn`, `object.update` or `object.destroy`.
    pub op: String,
    /// That verb's arguments, as the verb itself would take them, without
    /// `expect_revision` — the transaction supplies it.
    #[serde(default)]
    pub args: BTreeMap<String, Value>,
}

/// Several operations, all or none.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TransactionArgs {
    /// The operations, applied in order; at most 20.
    pub ops: Vec<Operation>,
    /// The revision this transaction expects.
    pub expect_revision: u64,
}

/// Reading or moving the history.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryArgs {
    /// `"list"`, `"undo"` or `"redo"`.
    pub op: String,
}

/// What a shot may be asked for.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShotArgs {
    /// Which `[[cameras]]` entry to shoot. Left out means the scene's own
    /// window camera, at the window's size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<String>,
    /// The instant to shoot, in seconds from the start of the timeline. Left
    /// out means the start.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<f64>,
    /// The digest the caller read most recently; refuses when the document is
    /// no longer the one that was read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expect_digest: Option<String>,
    /// The name the PNG is written under, as one file beside the scene. Left
    /// out means `shot-<at>.png`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    /// Put the picture itself in the answer, as `png_b64`. Left out, the
    /// answer carries only the digest and where the file stands — a session
    /// that reads a scene does not need every picture of it in the
    /// transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline: Option<bool>,
}

/// Why a tool refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    /// No object has that id.
    NoSuchObject {
        /// The id that was asked for.
        id: String,
    },
    /// A write named a revision the scene is past (or not yet at).
    StaleRevision {
        /// The revision the caller wrote against.
        expected: u64,
        /// The revision the scene is at.
        current: u64,
    },
    /// A patch touched structure, or invented a config key.
    NotPaintable {
        /// What was refused, and why.
        why: String,
    },
    /// The write would leave the scene with a problem it does not have now.
    Refused {
        /// Each problem the write would have introduced, in the words a
        /// validation would use for it.
        issues: Vec<String>,
    },
    /// No tool has that name.
    NoSuchTool {
        /// The name that was asked for.
        name: String,
    },
    /// The arguments did not have the shape the tool takes.
    BadArguments {
        /// What about them did not fit.
        why: String,
    },
    /// The verb needs a confirmation the caller did not give.
    NeedsConfirmation {
        /// What was not confirmed.
        what: String,
    },
    /// The history has nothing to move to.
    NoSuchRevision {
        /// The revision that is not in the history.
        revision: u64,
    },
    /// A transaction carried more operations than one may.
    TooManyOperations {
        /// How many were given.
        count: usize,
        /// The most one transaction may carry.
        max: usize,
    },
    /// No camera carries that id.
    NoSuchCamera {
        /// The id that was asked for.
        id: String,
        /// The ids the scene does carry, so the caller can correct itself.
        available: Vec<String>,
    },
    /// The time a shot is taken at cannot pin a clock.
    UnpinnedTime {
        /// What was wrong.
        why: String,
    },
    /// A shot named a digest the scene is no longer at.
    StaleDigest {
        /// The digest the caller shot against.
        expected: String,
        /// The digest the scene is at.
        current: String,
    },
    /// The name a shot is written under cannot name one file beside the
    /// scene.
    BadOutPath {
        /// What was wrong.
        why: String,
    },
    /// A shot needs a renderer, and this scene was opened without one.
    NoShooter,
    /// The renderer could not take the shot.
    ShotFailed {
        /// What went wrong, in the renderer's own words.
        why: String,
    },
}

impl fmt::Display for ToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchObject { id } => write!(f, "no object has id `{id}`"),
            Self::StaleRevision { expected, current } => write!(
                f,
                "expected revision {expected}, but the scene is at {current}: re-read it and try again"
            ),
            Self::NotPaintable { why } => f.write_str(why),
            Self::Refused { issues } => write!(
                f,
                "refused: the scene would be left with a problem it does not have, so nothing was \
                 changed — {}",
                issues.join("; ")
            ),
            Self::NoSuchTool { name } => write!(f, "no tool is named `{name}`"),
            Self::BadArguments { why } => write!(f, "the arguments do not fit: {why}"),
            Self::NeedsConfirmation { what } => write!(
                f,
                "{what} cannot be replayed from a document, so it needs `confirm_token = \"confirm\"`"
            ),
            Self::NoSuchRevision { revision } => {
                write!(f, "revision {revision} is not in the history")
            }
            Self::TooManyOperations { count, max } => {
                write!(f, "{count} operations in one transaction; at most {max}")
            }
            Self::NoSuchCamera { id, available } => {
                write!(f, "no camera has id `{id}`")?;
                if available.is_empty() {
                    write!(
                        f,
                        ": this scene names no `[[cameras]]` entry, so only the window camera \\
                         can be shot — call again without `camera`"
                    )
                } else {
                    write!(
                        f,
                        ": the `[[cameras]]` entries are {}",
                        available.join(", ")
                    )
                }
            }
            Self::UnpinnedTime { why } => write!(f, "the shot cannot be pinned to a time: {why}"),
            Self::StaleDigest { expected, current } => write!(
                f,
                "expected the document to hash {expected}, but it hashes {current}: re-read it \\
                 (`scene.describe`) and try again"
            ),
            Self::BadOutPath { why } => write!(f, "the shot's file name cannot be used: {why}"),
            Self::NoShooter => write!(
                f,
                "a shot needs a renderer, and this scene was opened without one"
            ),
            Self::ShotFailed { why } => write!(f, "the shot could not be taken: {why}"),
        }
    }
}

impl std::error::Error for ToolError {}

/// How a verb treats the scene, for a client that asks before it lets a model
/// call one. Serialized under the protocol's own names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Annotations {
    /// The verb only reads.
    #[serde(rename = "readOnlyHint")]
    pub read_only: bool,
    /// The verb may replace or remove what is there, rather than only add.
    #[serde(rename = "destructiveHint")]
    pub destructive: bool,
    /// Calling it again with the same arguments has no further effect.
    #[serde(rename = "idempotentHint")]
    pub idempotent: bool,
}

impl Annotations {
    /// A verb that only reads the scene.
    pub const fn reading() -> Self {
        Self {
            read_only: true,
            destructive: false,
            idempotent: true,
        }
    }

    /// A verb that adds to the scene and replaces nothing.
    pub const fn adding() -> Self {
        Self {
            read_only: false,
            destructive: false,
            idempotent: false,
        }
    }

    /// A verb that may replace or remove what is there.
    pub const fn changing() -> Self {
        Self {
            read_only: false,
            destructive: true,
            idempotent: false,
        }
    }
}

/// One tool, as `tools/list` reports it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ToolSpec {
    /// The verb.
    pub name: String,
    /// What it does, for a model that has to choose.
    pub description: String,
    /// The arguments' JSON Schema, derived from the argument type rather than
    /// written by hand, so it cannot drift from what the tool accepts.
    pub input_schema: Value,
    /// How the verb treats the scene.
    pub annotations: Annotations,
}

/// The most operations one transaction may carry.
pub const MAX_TRANSACTION_OPS: usize = 20;

/// The default number of objects one query returns.
pub const DEFAULT_QUERY_LIMIT: usize = 50;

/// The verbs, each with a schema derived from its argument type.
pub fn tools() -> Vec<ToolSpec> {
    fn spec<T: JsonSchema>(name: &str, description: &str, annotations: Annotations) -> ToolSpec {
        ToolSpec {
            name: name.to_owned(),
            description: description.to_owned(),
            input_schema: serde_json::to_value(schemars::schema_for!(T))
                .unwrap_or_else(|_| json!({ "type": "object" })),
            annotations,
        }
    }
    vec![
        spec::<DescribeArgs>(
            "scene_describe",
            "The scene's id, revision, digest, camera mode and how many objects it holds. Formerly `scene.describe`.",
            Annotations::reading(),
        ),
        spec::<GetArgs>(
            "object_get",
            "One object, by id, with its kind, transform and config. Formerly `object.get`.",
            Annotations::reading(),
        ),
        spec::<QueryArgs>(
            "object_query",
            "Objects of a kind, optionally where a config key has a value; returns ids and fields, not geometry. Formerly `object.query`.",
            Annotations::reading(),
        ),
        spec::<DiffArgs>(
            "scene_diff",
            "What changed between two revisions: the objects and the keys, so a change can be reviewed. Formerly `scene.diff`.",
            Annotations::reading(),
        ),
        spec::<SpawnArgs>(
            "object_spawn",
            "A new object from a kind a plugin owns, a config and a position; the id must be unused. Formerly `object.spawn`.",
            Annotations::adding(),
        ),
        spec::<UpdateArgs>(
            "object_update",
            "Change one object's paint — existing config keys, or the axes of its position — against an expected revision. Formerly `object.update`.",
            Annotations::changing(),
        ),
        spec::<ValidateArgs>(
            "scene_validate",
            "Check the document and report what is wrong with it. Formerly `scene.validate`.",
            Annotations::reading(),
        ),
        spec::<DestroyArgs>(
            "object_destroy",
            "Remove one object, with everything written under it. Replay cannot bring it back, so it needs `confirm_token = \"confirm\"`. Formerly `object.destroy`.",
            Annotations::changing(),
        ),
        spec::<TransactionArgs>(
            "scene_transaction",
            "Several operations, all or none, against one expected revision; one revision when it commits. Formerly `scene.transaction`.",
            Annotations::changing(),
        ),
        spec::<HistoryArgs>(
            "scene_history",
            "List the revisions, undo one, or redo one. Formerly `scene.history`.",
            Annotations::changing(),
        ),
        spec::<ShotArgs>(
            "scene_shot",
            "One picture of the scene as it stands: its digest and where the PNG stands, or the picture itself with `inline`. Needs a renderer on the server. Formerly `scene.shot`.",
            Annotations::reading(),
        ),
    ]
}

/// The name a tool answers to: the name `tools/list` publishes, or an older
/// dotted spelling of it, mapped onto the published one. The verbs are
/// published without dots — a consumer of this list writes tool names into
/// places where a dot is not a legal character — and a client written before
/// the rename keeps working: both spellings name the same verb and answer
/// identically. A name that maps to nothing names no tool.
pub fn resolve_tool_name(name: &str) -> Option<String> {
    let published = tools();
    let listed = |candidate: &str| published.iter().any(|tool| tool.name == candidate);
    if listed(name) {
        return Some(name.to_owned());
    }
    if name.contains('.') {
        let mapped = name.replace('.', "_");
        if listed(&mapped) {
            return Some(mapped);
        }
    }
    None
}

/// What checks a document beyond the envelope: the plugins that own its kinds.
///
/// It returns everything wrong with the document as the engine would find it
/// when mounting it — what `midori validate` prints, each issue in the words
/// of the plugin that raised it. The caller captures the registry and the
/// scene's directory; this crate never sees either.
pub type Checker = Arc<dyn Fn(&SceneDocument) -> Vec<SceneIssue> + Send + Sync>;

/// One picture of the scene: the PNG's bytes, its size, and where it stands.
#[derive(Debug)]
pub struct ShotImage {
    /// The PNG, as written.
    pub png: Vec<u8>,
    /// The picture's width, in pixels.
    pub width: u32,
    /// The picture's height, in pixels.
    pub height: u32,
    /// The file the picture stands in — the path the answer's `out_path`
    /// names.
    pub out_path: String,
}

/// Renders one frame of a scene document.
///
/// The verbs work on the document; this is the one thing they cannot do
/// alone. Whoever opens the scene with a renderer wires it here (see
/// [`SceneState::set_shooter`]); without one, `scene.shot` refuses rather
/// than pretends. The shooter is handed the document as it stands — not a
/// path — and the name to write under: a scene's pictures belong beside the
/// scene, because the renderer reads the scene's own files from the scene's
/// own directory.
pub trait ShotShooter: Send + Sync {
    /// Renders `document` from `camera` (the window camera when `None`) at
    /// `at` seconds, writes the PNG beside the scene under `out_path`, and
    /// says what went wrong in its own words when it could not.
    fn shoot(
        &self,
        document: &SceneDocument,
        camera: Option<&str>,
        at: Option<f64>,
        out_path: &str,
    ) -> Result<ShotImage, String>;
}

/// One change to the document, as it happened.
///
/// A process that shows the scene reads changes in the frames it draws, and
/// two changes can land between two frames. Each one is recorded here with its
/// own revision and digest, so a record of "what the window showed" can name
/// both rather than the later one alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// Which change this is, counted from the first: the same number
    /// [`SceneState::edits`] reports after it.
    pub edit: u64,
    /// The revision the document was at after it.
    pub revision: u64,
    /// The document's digest after it.
    pub digest: String,
    /// How many objects the scene held after it.
    pub objects: usize,
}

/// A scene being changed through the tool surface: the document, its revision,
/// its digest and enough history to undo.
#[derive(Clone)]
pub struct SceneState {
    document: SceneDocument,
    revision: u64,
    /// The document at each revision, so an undo restores rather than guesses.
    history: Vec<(u64, SceneDocument)>,
    /// Where the reading position is, when the caller has walked back.
    cursor: usize,
    /// What the plugins would refuse, when the caller has wired them in.
    checker: Option<Checker>,
    /// What is wrong with the current document, as it was admitted. A write is
    /// judged against this: it may fix problems, never add one.
    admitted: BTreeSet<String>,
    /// How many times the document has changed since the state was opened.
    edits: u64,
    /// Every change, in order, with the revision and digest it left behind.
    changes: Vec<Change>,
    /// The renderer a shot runs, when the caller wired one in. Nothing here
    /// renders by itself: this crate works on documents alone.
    shooter: Option<Arc<dyn ShotShooter>>,
}

impl fmt::Debug for SceneState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SceneState")
            .field("document", &self.document)
            .field("revision", &self.revision)
            .field(
                "history",
                &self
                    .history
                    .iter()
                    .map(|(revision, _)| revision)
                    .collect::<Vec<_>>(),
            )
            .field("cursor", &self.cursor)
            .field("checked_by_plugins", &self.checker.is_some())
            .field("admitted", &self.admitted)
            .field("edits", &self.edits)
            .field("changes", &self.changes)
            .field("shot_shooter", &self.shooter.is_some())
            .finish()
    }
}

impl SceneState {
    /// A scene opened for editing, at revision 1.
    ///
    /// The document is taken as it stands, whatever is wrong with it:
    /// [`Self::validate`] reports that, and a write may then repair it — one
    /// problem at a time, never by adding one.
    pub fn new(document: SceneDocument) -> Self {
        Self {
            admitted: document
                .find_issues()
                .iter()
                .map(ToString::to_string)
                .collect(),
            history: vec![(1, document.clone())],
            document,
            revision: 1,
            cursor: 0,
            checker: None,
            edits: 0,
            changes: Vec::new(),
            shooter: None,
        }
    }

    /// Has the plugins check every write, and [`Self::validate`].
    pub fn checked_by(
        mut self,
        checker: impl Fn(&SceneDocument) -> Vec<SceneIssue> + Send + Sync + 'static,
    ) -> Self {
        self.judge_with(checker);
        self
    }

    /// [`Self::checked_by`], in place — for a state that is already shared
    /// and cannot be taken by value.
    pub fn judge_with(
        &mut self,
        checker: impl Fn(&SceneDocument) -> Vec<SceneIssue> + Send + Sync + 'static,
    ) {
        self.checker = Some(Arc::new(checker));
        self.admitted = self.issue_set(&self.document);
    }

    /// The current revision.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The document as it stands.
    pub fn document(&self) -> &SceneDocument {
        &self.document
    }

    /// The document's digest: the same document always hashes to the same
    /// value, on any machine, so a replay can be compared.
    pub fn digest(&self) -> String {
        digest_of(&self.document)
    }

    /// Every revision the history holds, oldest first.
    pub fn revisions(&self) -> Vec<u64> {
        self.history.iter().map(|(revision, _)| *revision).collect()
    }

    /// Every change the document has been through, oldest first.
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    /// Wires the renderer a shot runs. See [`ShotShooter`].
    pub fn set_shooter(&mut self, shooter: Arc<dyn ShotShooter>) {
        self.shooter = Some(shooter);
    }

    /// The shooter wired in, when there is one.
    pub fn shooter(&self) -> Option<&Arc<dyn ShotShooter>> {
        self.shooter.as_ref()
    }

    /// Replaces the document with one that was read from somewhere else — a
    /// scene file that changed on disk — through the same gate a write passes.
    ///
    /// A reloaded document is authored text, and authored text is often
    /// temporarily wrong while it is being written; the gate is what keeps a
    /// half-saved file from blanking the window. A document that would leave
    /// the scene with a problem it does not have is refused, and nothing
    /// changes. A document that is identical to the current one is not a
    /// change either, so a file saved twice does not move the revision.
    pub fn reload(&mut self, document: SceneDocument) -> Result<u64, ToolError> {
        if document == self.document {
            return Ok(self.revision);
        }
        self.commit(document)?;
        Ok(self.revision)
    }

    /// How many times the document has changed since the state was opened — by
    /// a write, or by a step through the history.
    ///
    /// This is what a process showing the scene compares, frame by frame, with
    /// the number it has shown: a revision number is not that, because an undo
    /// goes back to a number the window has shown before.
    pub fn edits(&self) -> u64 {
        self.edits
    }

    /// Calls a tool by name with JSON arguments.
    ///
    /// The name is the one `tools/list` publishes, or an older dotted
    /// spelling of it — [`resolve_tool_name`] maps the two onto the one verb,
    /// so whoever calls this crate by hand and whoever calls over the wire
    /// meet the same tools.
    pub fn call(&mut self, name: &str, arguments: Value) -> Result<Value, ToolError> {
        let Some(resolved) = resolve_tool_name(name) else {
            return Err(ToolError::NoSuchTool {
                name: name.to_owned(),
            });
        };
        match resolved.as_str() {
            "scene_describe" => self.describe(arguments),
            "object_get" => self.get(arguments),
            "object_query" => self.query(arguments),
            "scene_diff" => self.diff(arguments),
            "object_spawn" => self.spawn(arguments),
            "object_update" => self.update(arguments),
            "scene_validate" => self.validate(arguments),
            "object_destroy" => self.destroy(arguments),
            "scene_transaction" => self.transaction(arguments),
            "scene_history" => self.history_op(arguments),
            "scene_shot" => self.shot(arguments),
            // `resolve_tool_name` answers with a listed name alone, so this
            // arm sits unread; it keeps the match total without a panic.
            other => Err(ToolError::NoSuchTool {
                name: other.to_owned(),
            }),
        }
    }

    // ---- reads -----------------------------------------------------------

    fn describe(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let _: DescribeArgs = parse(arguments)?;
        Ok(json!({
            "id": self.document.id,
            "revision": self.revision,
            "digest": self.digest(),
            "digest_algorithm": DIGEST_ALGORITHM,
            "objects": self.objects().count(),
            "camera": self.document.camera.as_ref().map(|camera| format!("{:?}", camera.mode)),
            // The scene's other eyes. Additive: a client written before
            // this key keeps reading the answer it always read.
            "cameras": self
                .document
                .cameras
                .iter()
                .map(|camera| {
                    json!({
                        "id": camera.id,
                        "width": camera.width,
                        "height": camera.height,
                        "mode": format!("{:?}", camera.mode),
                    })
                })
                .collect::<Vec<_>>(),
        }))
    }

    /// Takes one picture of the scene as it stands, with the shooter the
    /// caller wired in. The document is not changed and no revision is
    /// consumed: a picture is not an edit.
    fn shot(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: ShotArgs = parse(arguments)?;
        // Refuse before anything is rendered: a shot of a document the
        // caller has not read is an answer about a picture nobody asked
        // for, and a picture costs a render.
        let digest = self.digest();
        if let Some(expected) = &args.expect_digest
            && *expected != digest
        {
            return Err(ToolError::StaleDigest {
                expected: expected.clone(),
                current: digest.clone(),
            });
        }
        let at = pinned_time(args.at)?;
        let camera = match &args.camera {
            Some(id) => {
                if self.document.cameras.iter().all(|camera| &camera.id != id) {
                    return Err(ToolError::NoSuchCamera {
                        id: id.clone(),
                        available: self
                            .document
                            .cameras
                            .iter()
                            .map(|camera| camera.id.clone())
                            .collect(),
                    });
                }
                Some(id.clone())
            }
            None => None,
        };
        let name = shot_out_path(args.out_path.as_deref(), at)?;
        let shooter = self.shooter.clone().ok_or(ToolError::NoShooter)?;
        // The document is handed over as it stands, under this lock; the
        // answer names the revision and the digest it read with, so the
        // picture can be pinned to a document.
        let document = self.document.clone();
        let revision = self.revision;
        let image = shooter
            .shoot(&document, camera.as_deref(), at, &name)
            .map_err(|why| ToolError::ShotFailed { why })?;
        let mut body = json!({
            "scene_digest": digest,
            "revision": revision,
            "camera": camera,
            "at": at.unwrap_or(0.0),
            "width": image.width,
            "height": image.height,
            "mime": "image/png",
            "bytes": image.png.len(),
            "shot_digest": format!("{}:{}", DIGEST_ALGORITHM, sha256_hex(&image.png)),
            "out_path": image.out_path,
        });
        if args.inline.unwrap_or(false) {
            // Only when asked for: the answer the default gives — a digest
            // and a path — is what a session that reads a scene needs, and
            // every picture in a transcript is one a reader must skip.
            use base64::{Engine as _, engine::general_purpose::STANDARD};
            body["png_b64"] = json!(STANDARD.encode(image.png));
        }
        Ok(body)
    }

    fn get(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: GetArgs = parse(arguments)?;
        let node = self.find(&args.id).ok_or_else(|| ToolError::NoSuchObject {
            id: args.id.clone(),
        })?;
        Ok(node_json(node))
    }

    fn query(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: QueryArgs = parse(arguments)?;
        // An id that names nothing is not an empty answer but a refusal: the
        // caller asked for one object, and `object.get` refuses the same
        // question the same way.
        if let Some(wanted) = &args.id
            && self.find(wanted).is_none()
        {
            return Err(ToolError::NoSuchObject { id: wanted.clone() });
        }
        let limit = args.limit.unwrap_or(DEFAULT_QUERY_LIMIT);
        let found: Vec<Value> = self
            .objects()
            .filter(|node| args.id.as_ref().is_none_or(|id| &node.id == id))
            .filter(|node| args.kind.as_ref().is_none_or(|kind| &node.kind == kind))
            .filter(|node| match (&args.config_key, &args.config_value) {
                (Some(key), Some(wanted)) => node
                    .config
                    .get(key)
                    .is_some_and(|found| value_json(found) == *wanted),
                (Some(_), None) => true,
                (None, _) => true,
            })
            .take(limit)
            .map(node_json)
            .collect();
        Ok(json!({ "objects": found }))
    }

    fn diff(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: DiffArgs = parse(arguments)?;
        let from = self
            .document_at(args.from_revision)
            .ok_or(ToolError::NoSuchRevision {
                revision: args.from_revision,
            })?
            .clone();
        let to = self
            .document_at(args.to_revision)
            .ok_or(ToolError::NoSuchRevision {
                revision: args.to_revision,
            })?
            .clone();
        let before: BTreeMap<String, SceneNode> = from
            .nodes
            .iter()
            .flat_map(SceneNode::subtree)
            .map(|node| (node.id.clone(), node.clone()))
            .collect();
        let after: BTreeMap<String, SceneNode> = to
            .nodes
            .iter()
            .flat_map(SceneNode::subtree)
            .map(|node| (node.id.clone(), node.clone()))
            .collect();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let mut changed = Vec::new();
        for (id, node) in &after {
            match before.get(id) {
                None => added.push(id.clone()),
                Some(old) if old != node => changed.push(json!({
                    "id": id,
                    "keys": changed_keys(old, node),
                })),
                Some(_) => {}
            }
        }
        for id in before.keys() {
            if !after.contains_key(id) {
                removed.push(id.clone());
            }
        }
        Ok(json!({
            "from_revision": args.from_revision,
            "to_revision": args.to_revision,
            "added": added,
            "removed": removed,
            "changed": changed,
        }))
    }

    fn validate(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let _: ValidateArgs = parse(arguments)?;
        let issues = self.issues(&self.document);
        Ok(json!({
            "revision": self.revision,
            "digest": self.digest(),
            "checked_by": if self.checker.is_some() {
                json!(["envelope", "plugins"])
            } else {
                json!(["envelope"])
            },
            "valid": issues.is_empty(),
            "issues": issues
                .iter()
                .map(|issue| json!({ "object": issue.node_id, "problem": issue.message }))
                .collect::<Vec<_>>(),
        }))
    }

    // ---- writes ----------------------------------------------------------

    fn spawn(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: SpawnArgs = parse(arguments)?;
        self.expect(args.expect_revision)?;
        if self.find(&args.id).is_some() {
            return Err(ToolError::NotPaintable {
                why: format!("an object already has id `{}`", args.id),
            });
        }
        let node = SceneNode {
            id: args.id,
            kind: args.kind,
            transform: args.transform.map(position_to_transform),
            config: config_table(&args.config)?,
            children: Vec::new(),
        };
        let id = node.id.clone();
        let mut next = self.document.clone();
        next.nodes.push(node);
        self.commit(next)?;
        Ok(json!({ "id": id, "revision": self.revision, "digest": self.digest() }))
    }

    fn update(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: UpdateArgs = parse(arguments)?;
        self.expect(args.expect_revision)?;
        if args.transform.is_some_and(|patch| patch.is_empty()) {
            return Err(ToolError::BadArguments {
                why: "`transform` is empty: name an axis, `rotate`, or `scale`".into(),
            });
        }
        let mut next = self.document.clone();
        let node = find_in_mut(&mut next, &args.id).ok_or_else(|| ToolError::NoSuchObject {
            id: args.id.clone(),
        })?;
        // `id`, `kind` and `children` are structure: a paint verb does not
        // touch them, and an attempt is named rather than ignored.
        for key in args.config.keys() {
            if !node.config.contains_key(key) {
                return Err(ToolError::NotPaintable {
                    why: format!(
                        "`{key}` is not part of object `{}`: a config key has to exist before it can be painted",
                        args.id
                    ),
                });
            }
        }
        for (key, value) in args.config {
            node.config.insert(key, json_to_toml(value)?);
        }
        if let Some(patch) = args.transform {
            node.transform = Some(patch.over(node.transform));
        }
        if next == self.document {
            return Err(ToolError::BadArguments {
                why: format!(
                    "nothing would change: object `{}` already has those values",
                    args.id
                ),
            });
        }
        let digest = digest_of(&next);
        self.commit(next)?;
        Ok(json!({ "id": args.id, "revision": self.revision, "digest": digest }))
    }

    fn destroy(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: DestroyArgs = parse(arguments)?;
        self.expect(args.expect_revision)?;
        if args.confirm_token != "confirm" {
            return Err(ToolError::NeedsConfirmation {
                what: format!("removing object `{}`", args.id),
            });
        }
        let mut next = self.document.clone();
        if !remove_from(&mut next.nodes, &args.id) {
            return Err(ToolError::NoSuchObject {
                id: args.id.clone(),
            });
        }
        self.commit(next)?;
        Ok(json!({ "id": args.id, "revision": self.revision, "digest": self.digest() }))
    }

    fn transaction(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: TransactionArgs = parse(arguments)?;
        self.expect(args.expect_revision)?;
        if args.ops.len() > MAX_TRANSACTION_OPS {
            return Err(ToolError::TooManyOperations {
                count: args.ops.len(),
                max: MAX_TRANSACTION_OPS,
            });
        }
        // Applied to a copy: one refusal and the whole batch is refused, so
        // the revision a caller is told about means one thing.
        let mut next = self.document.clone();
        for operation in &args.ops {
            apply_to(&mut next, operation)?;
        }
        if next == self.document {
            return Err(ToolError::BadArguments {
                why: "nothing would change: the operations leave the scene as it is".into(),
            });
        }
        self.commit(next)?;
        Ok(json!({
            "revision": self.revision,
            "digest": self.digest(),
            "applied": args.ops.len(),
        }))
    }

    fn history_op(&mut self, arguments: Value) -> Result<Value, ToolError> {
        let args: HistoryArgs = parse(arguments)?;
        match args.op.as_str() {
            "list" => {
                return Ok(json!({
                    "revisions": self.revisions(),
                    "current": self.revision,
                }));
            }
            "undo" => {
                if self.cursor == 0 {
                    return Err(ToolError::NoSuchRevision {
                        revision: self.revision,
                    });
                }
                self.cursor -= 1;
            }
            "redo" => {
                if self.cursor + 1 >= self.history.len() {
                    return Err(ToolError::NoSuchRevision {
                        revision: self.revision,
                    });
                }
                self.cursor += 1;
            }
            other => {
                return Err(ToolError::BadArguments {
                    why: format!("`{other}` is not one of list, undo, redo"),
                });
            }
        }
        let (revision, document) = self.history[self.cursor].clone();
        self.document = document;
        self.revision = revision;
        self.admitted = self.issue_set(&self.document);
        self.edits += 1;
        let digest = self.digest();
        self.changes.push(Change {
            edit: self.edits,
            revision: self.revision,
            digest: digest.clone(),
            objects: self.objects().count(),
        });
        Ok(json!({ "revision": self.revision, "digest": digest }))
    }

    // ---- the pieces ------------------------------------------------------

    fn expect(&self, revision: u64) -> Result<(), ToolError> {
        if revision == self.revision {
            Ok(())
        } else {
            Err(ToolError::StaleRevision {
                expected: revision,
                current: self.revision,
            })
        }
    }

    /// Everything wrong with `document`: the envelope rules, then whatever the
    /// plugins say when they have been wired in.
    fn issues(&self, document: &SceneDocument) -> Vec<SceneIssue> {
        let mut issues = document.find_issues();
        if let Some(checker) = &self.checker {
            issues.extend(checker(document));
        }
        issues
    }

    fn issue_set(&self, document: &SceneDocument) -> BTreeSet<String> {
        self.issues(document)
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    /// Takes the document as the new state, one revision on — unless it would
    /// leave the scene with a problem it does not have.
    ///
    /// The comparison is by problem, not by object: a scene that already has
    /// two broken objects can be repaired one write at a time, because fixing
    /// one is not refused on account of the other. It is "no worse", which is
    /// what a window can be trusted with — never "already perfect".
    fn commit(&mut self, next: SceneDocument) -> Result<(), ToolError> {
        let after = self.issue_set(&next);
        let introduced: Vec<String> = after.difference(&self.admitted).cloned().collect();
        if !introduced.is_empty() {
            return Err(ToolError::Refused { issues: introduced });
        }
        self.revision += 1;
        self.edits += 1;
        self.changes.push(Change {
            edit: self.edits,
            revision: self.revision,
            digest: digest_of(&next),
            objects: next.walk().count(),
        });
        // A write after an undo starts a new line of history rather than
        // resurrecting the branch that was undone.
        self.history.truncate(self.cursor + 1);
        self.history.push((self.revision, next.clone()));
        self.cursor = self.history.len() - 1;
        self.document = next;
        self.admitted = after;
        Ok(())
    }

    fn document_at(&self, revision: u64) -> Option<&SceneDocument> {
        self.history
            .iter()
            .find(|(at, _)| *at == revision)
            .map(|(_, document)| document)
    }

    fn objects(&self) -> impl Iterator<Item = &SceneNode> {
        self.document.nodes.iter().flat_map(SceneNode::subtree)
    }

    fn find(&self, id: &str) -> Option<&SceneNode> {
        self.objects().find(|node| node.id == id)
    }
}

/// The digest of a document: its TOML, hashed. Two engines that agree on the
/// document agree on the digest, whatever they drew.
pub fn digest_of(document: &SceneDocument) -> String {
    use sha2::{Digest, Sha256};
    let text = toml::to_string(document).unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// The hex of the SHA-256 of some bytes. A shot's digest names the picture's
/// bytes, not the document's: two engines that agree on the document can
/// still disagree on a pixel, and a picture is its bytes.
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

/// The time a shot is taken at. A time that is not a finite number of
/// seconds cannot pin a clock, and a shot that cannot be pinned is not a
/// picture of an instant.
fn pinned_time(at: Option<f64>) -> Result<Option<f64>, ToolError> {
    match at {
        Some(value) if value.is_finite() => Ok(Some(value)),
        Some(value) => Err(ToolError::UnpinnedTime {
            why: format!("{value} is not a finite number of seconds from the timeline's start"),
        }),
        None => Ok(None),
    }
}

/// The name a shot is written under: one file beside the scene, and the one
/// format this surface names. Unnamed, the shot names itself by its instant,
/// so two shots of the same instant land in one file and a shot of another
/// instant does not overwrite them.
fn shot_out_path(out_path: Option<&str>, at: Option<f64>) -> Result<String, ToolError> {
    let name = match out_path {
        Some(name) => name.to_owned(),
        None => return Ok(format!("shot-{}.png", at.unwrap_or(0.0))),
    };
    if name.is_empty() {
        return Err(ToolError::BadOutPath {
            why: "the name is empty".to_owned(),
        });
    }
    if name.contains(['/', '\\']) {
        return Err(ToolError::BadOutPath {
            why: format!("`{name}` names a directory; a shot is one file beside the scene"),
        });
    }
    match name.rsplit('.').next() {
        Some(extension) if extension.eq_ignore_ascii_case("png") => Ok(name),
        Some(extension) => Err(ToolError::BadOutPath {
            why: format!(
                "`{extension}` names a format this surface does not write; a shot is a `.png`",
            ),
        }),
        None => Err(ToolError::BadOutPath {
            why: "the name has no `.png` extension".to_owned(),
        }),
    }
}

/// One scene node as the tool surface reports it.
fn node_json(node: &SceneNode) -> Value {
    let transform = node.transform.map(|written| {
        let mut shown = json!({
            "x": written.x, "y": written.y, "z": written.z,
        });
        // Additive wire compatibility: documents written before rotation and
        // scale existed keep the exact old response, while a client looking at
        // a transformed object sees the whole document state.
        if !written.rotation_is_zero() {
            shown["rotate"] = json!(written.rotate);
        }
        if !written.scale_is_one() {
            shown["scale"] = json!(written.scale);
        }
        shown
    });
    json!({
        "id": node.id,
        "kind": node.kind,
        "transform": transform,
        "config": node
            .config
            .iter()
            .map(|(key, value)| (key.clone(), value_json(value)))
            .collect::<BTreeMap<_, _>>(),
    })
}

/// A TOML value as JSON, so the surface speaks one language.
fn value_json(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text.clone()),
        toml::Value::Integer(number) => json!(number),
        toml::Value::Float(number) => json!(number),
        toml::Value::Boolean(flag) => json!(flag),
        toml::Value::Datetime(when) => Value::String(when.to_string()),
        toml::Value::Array(items) => Value::Array(items.iter().map(value_json).collect()),
        toml::Value::Table(table) => Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.clone(), value_json(value)))
                .collect(),
        ),
    }
}

/// A JSON value as TOML, refusing what TOML cannot hold.
fn json_to_toml(value: Value) -> Result<toml::Value, ToolError> {
    Ok(match value {
        Value::Null => {
            return Err(ToolError::BadArguments {
                why: "a config value cannot be null".into(),
            });
        }
        Value::Bool(flag) => toml::Value::Boolean(flag),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => toml::Value::Integer(whole),
            (None, Some(fraction)) => toml::Value::Float(fraction),
            _ => {
                return Err(ToolError::BadArguments {
                    why: format!("{number} is not a number TOML can hold"),
                });
            }
        },
        Value::String(text) => toml::Value::String(text),
        Value::Array(items) => toml::Value::Array(
            items
                .into_iter()
                .map(json_to_toml)
                .collect::<Result<Vec<_>, _>>()?,
        ),
        Value::Object(map) => {
            let mut table = toml::Table::new();
            for (key, value) in map {
                table.insert(key, json_to_toml(value)?);
            }
            toml::Value::Table(table)
        }
    })
}

/// A config map from the wire, with its values converted.
fn config_table(config: &BTreeMap<String, Value>) -> Result<toml::Table, ToolError> {
    let mut table = toml::Table::new();
    for (key, value) in config {
        table.insert(key.clone(), json_to_toml(value.clone())?);
    }
    Ok(table)
}

/// A position as the document writes one.
fn position_to_transform(position: Position) -> TransformSpec {
    TransformSpec {
        x: position.x,
        y: position.y,
        z: position.z,
        rotate: position.rotate.unwrap_or([0.0; 3]),
        scale: position.scale.unwrap_or([1.0; 3]),
    }
}

/// The object an operation names, or the reason `args` does not name one.
fn operation_target<'a>(operation: &Operation, args: &'a Value) -> Result<&'a str, ToolError> {
    let id = args
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| ToolError::BadArguments {
            why: format!("`{}` needs an `id`", operation.op),
        })?;
    Ok(id)
}

/// Applies one operation to a document, for a transaction.
///
/// The rules are the verb's own, read from its own types rather than a second
/// time by hand, so a transaction cannot accept what the verb would refuse.
fn apply_to(document: &mut SceneDocument, operation: &Operation) -> Result<(), ToolError> {
    let args = json!(operation.args);
    let fits = |error: serde_json::Error| ToolError::BadArguments {
        why: format!("`{}`: {error}", operation.op),
    };
    match operation.op.as_str() {
        "object.spawn" => {
            // The transaction supplies the revision, so the operation does not
            // carry one; a stand-in lets the verb's own type do the reading.
            let mut fields = args.clone();
            if let Some(object) = fields.as_object_mut() {
                object.insert("expect_revision".into(), json!(1));
            }
            let parsed: SpawnArgs = serde_json::from_value(fields).map_err(fits)?;
            if document
                .nodes
                .iter()
                .flat_map(SceneNode::subtree)
                .any(|node| node.id == parsed.id)
            {
                return Err(ToolError::NotPaintable {
                    why: format!("an object already has id `{}`", parsed.id),
                });
            }
            document.nodes.push(SceneNode {
                id: parsed.id,
                kind: parsed.kind,
                transform: parsed.transform.map(position_to_transform),
                config: config_table(&parsed.config)?,
                children: Vec::new(),
            });
            Ok(())
        }
        "object.update" => {
            let id = operation_target(operation, &args)?;
            let patch: TransformPatch = match args.get("transform") {
                None | Some(Value::Null) => TransformPatch::default(),
                Some(value) => serde_json::from_value(value.clone()).map_err(fits)?,
            };
            if patch.is_empty() && !args.get("config").is_some_and(Value::is_object) {
                return Err(ToolError::BadArguments {
                    why: format!(
                        "`{}` needs a `config` object, a `transform`, or both",
                        operation.op
                    ),
                });
            }
            let config = match args.get("config") {
                None => BTreeMap::new(),
                Some(value) => serde_json::from_value::<BTreeMap<String, Value>>(value.clone())
                    .map_err(fits)?,
            };
            let node = find_in_mut(document, id)
                .ok_or_else(|| ToolError::NoSuchObject { id: id.into() })?;
            for key in config.keys() {
                if !node.config.contains_key(key) {
                    return Err(ToolError::NotPaintable {
                        why: format!("`{key}` is not part of object `{id}`"),
                    });
                }
            }
            for (key, value) in config {
                node.config.insert(key, json_to_toml(value)?);
            }
            if !patch.is_empty() {
                node.transform = Some(patch.over(node.transform));
            }
            Ok(())
        }
        "object.destroy" => {
            let id = operation_target(operation, &args)?;
            if args.get("confirm_token").and_then(Value::as_str) != Some("confirm") {
                return Err(ToolError::NeedsConfirmation {
                    what: format!("removing object `{id}`"),
                });
            }
            if !remove_from(&mut document.nodes, id) {
                return Err(ToolError::NoSuchObject { id: id.into() });
            }
            Ok(())
        }
        other => Err(ToolError::BadArguments {
            why: format!("`{other}` is not a transaction operation"),
        }),
    }
}

/// Finds an object in a document, subtrees included.
fn find_in_mut<'a>(document: &'a mut SceneDocument, id: &str) -> Option<&'a mut SceneNode> {
    fn walk<'a>(nodes: &'a mut [SceneNode], id: &str) -> Option<&'a mut SceneNode> {
        for node in nodes {
            if node.id == id {
                return Some(node);
            }
            if let Some(found) = walk(&mut node.children, id) {
                return Some(found);
            }
        }
        None
    }
    walk(&mut document.nodes, id)
}

/// Removes an object from a list of roots or their subtrees.
fn remove_from(nodes: &mut Vec<SceneNode>, id: &str) -> bool {
    if let Some(index) = nodes.iter().position(|node| node.id == id) {
        nodes.remove(index);
        return true;
    }
    nodes
        .iter_mut()
        .any(|node| remove_from(&mut node.children, id))
}

/// Which keys of a node differ, for `scene.diff`.
fn changed_keys(before: &SceneNode, after: &SceneNode) -> Vec<String> {
    let mut keys = Vec::new();
    if before.kind != after.kind {
        keys.push("kind".to_owned());
    }
    if before.transform != after.transform {
        keys.push("transform".to_owned());
    }
    for key in after.config.keys().chain(before.config.keys()) {
        let named = format!("config.{key}");
        if before.config.get(key) != after.config.get(key) && !keys.contains(&named) {
            keys.push(named);
        }
    }
    keys
}

/// Parses a tool's arguments, saying what was wrong rather than guessing.
fn parse<T: for<'de> Deserialize<'de>>(arguments: Value) -> Result<T, ToolError> {
    serde_json::from_value(arguments).map_err(|error| ToolError::BadArguments {
        why: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    const SCENE: &str = r##"
schema = 1
id = "demo"

[[nodes]]
id = "plate"
kind = "shape.rect"
[nodes.transform]
x = 10.0
y = 0.5
[nodes.config]
size = [100.0, 50.0]
color = "#334155"

[[nodes]]
id = "label"
kind = "ui.text"
[nodes.config]
text = "hello"
color = "#e6edf3"
"##;

    fn state() -> SceneState {
        SceneState::new(SceneDocument::parse(SCENE).unwrap())
    }

    fn call(state: &mut SceneState, name: &str, arguments: Value) -> Result<Value, ToolError> {
        state.call(name, arguments)
    }

    /// What a registry says about a colour, in the shape a real plugin says
    /// it: a `color` has to be a CSS-style hex string. A value that is not a
    /// string at all is refused too — a checker that only looks at strings
    /// would let a number through where the real plugin would not, and a test
    /// built on it would prove nothing.
    fn colour_issues(document: &SceneDocument) -> Vec<SceneIssue> {
        let is_hex = |text: &str| {
            text.len() == 7
                && text.starts_with('#')
                && text[1..].bytes().all(|byte| byte.is_ascii_hexdigit())
        };
        document
            .walk()
            .filter_map(|node| {
                let value = node.config.get("color")?;
                let problem = match value.as_str() {
                    Some(text) if is_hex(text) => return None,
                    Some(text) => format!("`color` `{text}` is not a CSS-style hex color"),
                    None => "`color` has to be a CSS-style hex color such as `#334155`".to_owned(),
                };
                Some(SceneIssue {
                    node_id: Some(node.id.clone()),
                    message: problem,
                })
            })
            .collect()
    }

    /// A state whose plugins refuse any colour that is not a CSS-style hex
    /// string.
    fn state_with_plugins() -> SceneState {
        state().checked_by(colour_issues)
    }

    #[test]
    fn every_tool_is_listed_and_every_schema_is_derived_from_a_type() {
        let tools = tools();
        assert_eq!(tools.len(), 11);
        let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "scene_describe",
                "object_get",
                "object_query",
                "scene_diff",
                "object_spawn",
                "object_update",
                "scene_validate",
                "object_destroy",
                "scene_transaction",
                "scene_history",
                "scene_shot",
            ]
        );
        for tool in &tools {
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
            assert!(!tool.description.is_empty(), "{}", tool.name);
        }
        // A verb that takes nothing is an object with nothing in it; a verb
        // that takes arguments names them, because the schema comes from the
        // type rather than from a hand-written string.
        for (name, fields) in [
            ("object_get", vec!["id"]),
            (
                "object_query",
                vec!["id", "kind", "config_key", "config_value", "limit"],
            ),
            (
                "scene_shot",
                vec!["camera", "at", "expect_digest", "out_path", "inline"],
            ),
            ("scene_diff", vec!["from_revision", "to_revision"]),
            (
                "object_spawn",
                vec!["id", "kind", "config", "transform", "expect_revision"],
            ),
            (
                "object_destroy",
                vec!["id", "expect_revision", "confirm_token"],
            ),
            ("scene_transaction", vec!["ops", "expect_revision"]),
            ("scene_history", vec!["op"]),
        ] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let properties = tool.input_schema["properties"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} declares no properties: {}", tool.input_schema));
            for field in fields {
                assert!(
                    properties.contains_key(field),
                    "{name}.{field}: {properties:?}"
                );
            }
        }
        for name in ["scene_describe", "scene_validate"] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert!(
                tool.input_schema["properties"]
                    .as_object()
                    .is_none_or(|properties| properties.is_empty()),
                "{name} takes nothing: {}",
                tool.input_schema
            );
        }
        // Spelled out once, so a renamed field shows up here: the update verb
        // takes an id, a config map, a position and the revision it expects.
        let update = tools
            .iter()
            .find(|tool| tool.name == "object_update")
            .unwrap();
        let properties = update.input_schema["properties"].as_object().unwrap();
        for field in ["id", "config", "transform", "expect_revision"] {
            assert!(properties.contains_key(field), "{field}: {properties:?}");
        }
        assert!(
            update.input_schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|required| required == "expect_revision")
        );
    }

    #[test]
    fn every_tool_says_how_it_treats_the_scene_under_the_protocols_own_names() {
        let reading = [
            "scene_describe",
            "object_get",
            "object_query",
            "scene_diff",
            "scene_validate",
            "scene_shot",
        ];
        for tool in tools() {
            let hints = serde_json::to_value(tool.annotations).unwrap();
            let expected = if reading.contains(&tool.name.as_str()) {
                json!({ "readOnlyHint": true, "destructiveHint": false, "idempotentHint": true })
            } else if tool.name == "object_spawn" {
                json!({ "readOnlyHint": false, "destructiveHint": false, "idempotentHint": false })
            } else {
                json!({ "readOnlyHint": false, "destructiveHint": true, "idempotentHint": false })
            };
            assert_eq!(hints, expected, "{}", tool.name);
        }
    }

    #[test]
    fn the_surface_says_which_protocol_revision_it_is_written_against() {
        // A `YYYY-MM-DD` revision, as the protocol spells them.
        assert_eq!(PROTOCOL_REVISION.len(), 10);
        assert_eq!(
            PROTOCOL_REVISION.chars().filter(|c| *c == '-').count(),
            2,
            "{PROTOCOL_REVISION}"
        );
        // A date the protocol could have written: digits and dashes only, so
        // a typo cannot pass as a revision.
        assert!(
            PROTOCOL_REVISION
                .chars()
                .all(|c| c.is_ascii_digit() || c == '-'),
            "{PROTOCOL_REVISION}"
        );
        // And how it names itself in a result's `_meta`: an `Implementation`,
        // which is a name and a version and nothing this crate invents.
        let info = server_info();
        assert_eq!(
            info,
            json!({ "name": "midori", "version": env!("CARGO_PKG_VERSION") })
        );
    }

    #[test]
    fn a_write_changes_the_document_and_moves_the_revision() {
        let mut state = state();
        let before = state.revision();
        let answer = call(
            &mut state,
            "object.update",
            json!({
                "id": "plate",
                "config": { "color": "#58a6ff" },
                "expect_revision": before,
            }),
        )
        .unwrap();
        assert_eq!(answer["revision"], before + 1);
        assert_eq!(state.revision(), before + 1);
        assert_eq!(
            state.edits(),
            1,
            "a process showing the scene keys off this"
        );
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["config"]["color"], "#58a6ff");
    }

    #[test]
    fn a_refused_write_changes_nothing_and_does_not_move_the_revision() {
        let mut state = state();
        let revision = state.revision();
        let digest = state.digest();

        // Structure is not paint.
        for arguments in [
            json!({ "id": "plate", "config": { "kind": "ui.text" }, "expect_revision": revision }),
            json!({ "id": "plate", "config": { "invented": 1 }, "expect_revision": revision }),
        ] {
            let error = call(&mut state, "object.update", arguments).unwrap_err();
            assert!(matches!(error, ToolError::NotPaintable { .. }), "{error}");
            assert_eq!(state.revision(), revision);
            assert_eq!(state.digest(), digest);
        }

        // A stale write is refused, and says which revision to read.
        let stale = call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#ffffff" }, "expect_revision": revision + 7 }),
        )
        .unwrap_err();
        assert!(matches!(stale, ToolError::StaleRevision { .. }), "{stale}");
        assert_eq!(state.revision(), revision);

        // Removal needs the caller to mean it.
        for arguments in [
            json!({ "id": "label", "expect_revision": revision, "confirm_token": "please" }),
            // Nothing said at all reads the same as something else said.
            json!({ "id": "label", "expect_revision": revision }),
        ] {
            let unconfirmed = call(&mut state, "object.destroy", arguments).unwrap_err();
            assert!(matches!(unconfirmed, ToolError::NeedsConfirmation { .. }));
            assert_eq!(state.revision(), revision);
            assert_eq!(state.digest(), digest);
        }
        assert_eq!(state.edits(), 0, "a refusal is not a change");
    }

    #[test]
    fn a_write_that_would_break_the_envelope_is_refused_and_costs_no_revision() {
        // Each of these used to commit. The document it produced broke an
        // envelope rule, and a document that breaks one is not mounted at all:
        // one bad write, and the window went blank with a revision to show for
        // it.
        let bad_writes: [(&str, Value); 5] = [
            (
                "object.spawn",
                json!({ "id": "Not An Id", "kind": "shape.rect", "expect_revision": 1 }),
            ),
            (
                "object.spawn",
                json!({ "id": "third", "kind": "not-a-kind", "expect_revision": 1 }),
            ),
            // Finite as a 64-bit number, infinite as the 32-bit one a position
            // is made of.
            (
                "object.update",
                json!({ "id": "plate", "transform": { "x": 1e39 }, "expect_revision": 1 }),
            ),
            // The last object cannot go: a scene needs at least one node.
            (
                "object.destroy",
                json!({ "id": "plate", "expect_revision": 1, "confirm_token": "confirm" }),
            ),
            (
                "scene.transaction",
                json!({
                    "expect_revision": 1,
                    "ops": [ { "op": "object.spawn", "args": { "id": "third", "kind": "nope" } } ],
                }),
            ),
        ];
        // The destroy above needs the label gone first to be the *last* one.
        let mut state = state();
        call(
            &mut state,
            "object.destroy",
            json!({ "id": "label", "expect_revision": 1, "confirm_token": "confirm" }),
        )
        .unwrap();
        assert_eq!(state.revision(), 2, "removing one of two objects is fine");
        for (name, mut arguments) in bad_writes {
            if let Some(object) = arguments.as_object_mut() {
                object.insert("expect_revision".into(), json!(state.revision()));
            }
            let error = call(&mut state, name, arguments.clone()).unwrap_err();
            assert!(
                matches!(error, ToolError::Refused { .. }),
                "{name} {arguments}: {error}"
            );
            assert_eq!(state.revision(), 2, "{name}");
            assert_eq!(state.edits(), 1, "{name}: nothing was a change");
        }
    }

    #[test]
    fn a_write_a_plugin_would_refuse_is_refused_once_the_plugins_are_wired_in() {
        // Without the plugins the envelope cannot see a colour: this commits,
        // and the object then goes missing when the scene is mounted.
        let mut bare = state();
        call(
            &mut bare,
            "object.update",
            json!({ "id": "plate", "config": { "color": "red" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert_eq!(bare.revision(), 2);

        // With them it is refused, by name, and costs nothing.
        let mut wired = state_with_plugins();
        let error = call(
            &mut wired,
            "object.update",
            json!({ "id": "plate", "config": { "color": "red" }, "expect_revision": 1 }),
        )
        .unwrap_err();
        let ToolError::Refused { issues } = &error else {
            panic!("expected a refusal, got {error}");
        };
        assert_eq!(
            issues.as_slice(),
            ["node `plate`: `color` `red` is not a CSS-style hex color"],
            "the plugin's own words come back, for the object it concerns"
        );
        assert_eq!(wired.revision(), 1);
        assert_eq!(wired.edits(), 0);
        // A good value is still a write.
        call(
            &mut wired,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#ff0000" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert_eq!(wired.revision(), 2);
    }

    #[test]
    fn a_broken_scene_can_be_repaired_one_write_at_a_time_but_not_made_worse() {
        // Two objects a plugin refuses, opened as they are.
        let broken = SCENE
            .replacen("color = \"#334155\"", "color = \"slate\"", 1)
            .replacen("color = \"#e6edf3\"", "color = \"white\"", 1);
        let mut state =
            SceneState::new(SceneDocument::from_text(&broken).unwrap()).checked_by(colour_issues);
        let report = call(&mut state, "scene.validate", json!({})).unwrap();
        assert_eq!(report["valid"], false, "{report}");

        // Fixing one is not refused on account of the other.
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#334155" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert_eq!(state.revision(), 2);

        // A third broken value is refused: "no worse" is the rule, not
        // "already broken, so anything goes".
        for wrong in [json!(5), json!("black"), json!("#GGGGGG")] {
            let error = call(
                &mut state,
                "object.update",
                json!({ "id": "label", "config": { "color": wrong }, "expect_revision": 2 }),
            )
            .unwrap_err();
            assert!(
                matches!(error, ToolError::Refused { .. }),
                "{wrong}: {error}"
            );
        }
        assert_eq!(state.revision(), 2);
        // Painting something else on the broken object leaves its problem
        // exactly as it was, and so goes through.
        call(
            &mut state,
            "object.update",
            json!({ "id": "label", "config": { "text": "hi" }, "expect_revision": 2 }),
        )
        .unwrap();
        assert_eq!(state.revision(), 3);

        // And the repair finishes.
        call(
            &mut state,
            "object.update",
            json!({ "id": "label", "config": { "color": "#e6edf3" }, "expect_revision": 3 }),
        )
        .unwrap();
        let report = call(&mut state, "scene.validate", json!({})).unwrap();
        assert_eq!(report["valid"], true, "{report}");
        assert_eq!(report["issues"], json!([]), "{report}");

        // And what was repaired cannot be broken again. The account of what
        // is wrong moves with every write: were it to stay as it was when
        // the scene was opened, this would pass as "nothing new".
        let again = call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "slate" }, "expect_revision": 4 }),
        )
        .unwrap_err();
        assert!(matches!(again, ToolError::Refused { .. }), "{again}");
        assert_eq!(state.revision(), 4);
    }

    #[test]
    fn stepping_back_through_the_history_takes_the_account_of_what_is_wrong_along() {
        // Broken, repaired, then stepped back: the scene is broken again, by
        // exactly what broke it before.
        let broken = SCENE.replacen("color = \"#334155\"", "color = \"slate\"", 1);
        let mut state =
            SceneState::new(SceneDocument::from_text(&broken).unwrap()).checked_by(colour_issues);
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#334155" }, "expect_revision": 1 }),
        )
        .unwrap();
        call(&mut state, "scene.history", json!({ "op": "undo" })).unwrap();
        assert_eq!(state.revision(), 1);
        // A write that leaves the old problem exactly as it was is not making
        // the scene worse, and must not be refused as if it were new.
        call(
            &mut state,
            "object.update",
            json!({ "id": "label", "config": { "text": "still broken next door" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert_eq!(state.revision(), 2);
        // And a second problem on top is still refused.
        let error = call(
            &mut state,
            "object.update",
            json!({ "id": "label", "config": { "color": "white" }, "expect_revision": 2 }),
        )
        .unwrap_err();
        assert!(matches!(error, ToolError::Refused { .. }), "{error}");
    }

    #[test]
    fn the_validation_verb_says_who_checked_and_what_they_found() {
        // A document whose node id breaks the rule is reported by the verb,
        // which is the whole point of having it.
        let broken = SCENE.replace("id = \"plate\"", "id = \"Not An Id\"");
        let mut state = SceneState::new(SceneDocument::from_text(&broken).unwrap());
        let report = call(&mut state, "scene.validate", json!({})).unwrap();
        let issues = report["issues"].as_array().unwrap();
        assert!(!issues.is_empty(), "{report}");
        assert_eq!(report["valid"], false, "{report}");
        assert_eq!(
            report["checked_by"],
            json!(["envelope"]),
            "no plugins are wired in, and the answer does not pretend otherwise"
        );
        assert!(
            issues.iter().any(|issue| issue["problem"]
                .as_str()
                .is_some_and(|problem| problem.contains("node id"))),
            "{report}"
        );

        // With the plugins wired in, they are named — and it is they who find
        // a value the envelope is happy with.
        let painted = SCENE.replacen("color = \"#334155\"", "color = \"slate\"", 1);
        let mut wired =
            SceneState::new(SceneDocument::from_text(&painted).unwrap()).checked_by(|_| {
                vec![SceneIssue {
                    node_id: Some("plate".into()),
                    message: "`color` `slate` is not a CSS-style hex color".into(),
                }]
            });
        let report = call(&mut wired, "scene.validate", json!({})).unwrap();
        assert_eq!(report["checked_by"], json!(["envelope", "plugins"]));
        assert_eq!(report["valid"], false, "{report}");
        assert_eq!(
            report["issues"],
            json!([{ "object": "plate", "problem": "`color` `slate` is not a CSS-style hex color" }]),
            "{report}"
        );

        // A scene that is fine reports nothing.
        let mut clean = state_with_plugins();
        let report = call(&mut clean, "scene.validate", json!({})).unwrap();
        assert_eq!(report["issues"], json!([]), "{report}");
        assert_eq!(report["valid"], true, "{report}");
        assert_eq!(report["revision"], 1);
    }

    #[test]
    fn a_transform_patch_keeps_the_axes_it_does_not_name() {
        let mut state = state();
        // The plate stands at (10, 0.5, 0). "Move it to x = 25" must not drop
        // it to the floor or lift it: it used to, because the patch replaced
        // the whole position and read as (25, 0, 0).
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "transform": { "x": 25.0 }, "expect_revision": 1 }),
        )
        .unwrap();
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["transform"], json!({ "x": 25.0, "y": 0.5, "z": 0.0 }));

        // An object with no position gets one from the axes it is given.
        call(
            &mut state,
            "object.update",
            json!({ "id": "label", "transform": { "z": -1.5 }, "expect_revision": 2 }),
        )
        .unwrap();
        let label = call(&mut state, "object.get", json!({ "id": "label" })).unwrap();
        assert_eq!(label["transform"], json!({ "x": 0.0, "y": 0.0, "z": -1.5 }));

        // The same patch, inside a transaction.
        call(
            &mut state,
            "scene.transaction",
            json!({
                "expect_revision": 3,
                "ops": [ { "op": "object.update", "args": { "id": "plate", "transform": { "y": 2.0 } } } ],
            }),
        )
        .unwrap();
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["transform"], json!({ "x": 25.0, "y": 2.0, "z": 0.0 }));

        // And the diff still says the transform moved.
        let diff = call(
            &mut state,
            "scene.diff",
            json!({ "from_revision": 3, "to_revision": 4 }),
        )
        .unwrap();
        assert_eq!(diff["changed"][0]["keys"], json!(["transform"]), "{diff}");

        let turned = TransformSpec {
            rotate: [0.3, 0.6, -0.2],
            scale: [2.0, 3.0, 4.0],
            ..Default::default()
        };
        let moved = TransformPatch {
            x: Some(8.0),
            ..Default::default()
        }
        .over(Some(turned));
        assert_eq!(moved.x, 8.0);
        assert_eq!(moved.rotate, turned.rotate, "a translation is not a reset");
        assert_eq!(
            moved.scale, turned.scale,
            "a translation is not a unit scale"
        );

        let mut node = state.document.find("plate").unwrap().clone();
        node.transform = Some(turned);
        let shown = node_json(&node);
        assert_eq!(shown["transform"]["rotate"], json!(turned.rotate));
        assert_eq!(shown["transform"]["scale"], json!(turned.scale));
        node.transform = Some(TransformSpec::default());
        assert_eq!(
            node_json(&node)["transform"],
            json!({ "x": 0.0, "y": 0.0, "z": 0.0 }),
            "the old response gains no default fields"
        );

        call(
            &mut state,
            "object.update",
            json!({
                "id": "plate",
                "transform": { "rotate": [1.0, 0.0, 0.0], "scale": [2.0, 3.0, 4.0] },
                "expect_revision": 4
            }),
        )
        .unwrap();
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["transform"]["x"], 25.0);
        assert_eq!(plate["transform"]["y"], 2.0);
        assert_eq!(plate["transform"]["rotate"], json!([1.0, 0.0, 0.0]));
        assert_eq!(plate["transform"]["scale"], json!([2.0, 3.0, 4.0]));

        call(
            &mut state,
            "object.spawn",
            json!({
                "id": "turned",
                "kind": "shape.rect",
                "config": { "size": [1.0, 1.0] },
                "transform": { "rotate": [0.3, 0.6, -0.2], "scale": [2.0, 2.0, 2.0] },
                "expect_revision": 5
            }),
        )
        .unwrap();
        let spawned = call(&mut state, "object.get", json!({ "id": "turned" })).unwrap();
        assert_eq!(spawned["transform"]["rotate"], json!(turned.rotate));
        assert_eq!(spawned["transform"]["scale"], json!([2.0, 2.0, 2.0]));
    }

    #[test]
    fn a_write_that_would_change_nothing_is_refused() {
        let mut state = state();
        for arguments in [
            // The values it already has.
            json!({ "id": "plate", "config": { "color": "#334155" }, "expect_revision": 1 }),
            // The position it already stands in.
            json!({ "id": "plate", "transform": { "x": 10.0 }, "expect_revision": 1 }),
            // Nothing at all.
            json!({ "id": "plate", "expect_revision": 1 }),
            // An axis list with no axis in it.
            json!({ "id": "plate", "transform": {}, "expect_revision": 1 }),
        ] {
            let error = call(&mut state, "object.update", arguments.clone()).unwrap_err();
            assert!(
                matches!(error, ToolError::BadArguments { .. }),
                "{arguments}: {error}"
            );
        }
        let error = call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "transform": {}, "expect_revision": 1 }),
        )
        .unwrap_err();
        assert!(error.to_string().contains("`rotate`"), "{error}");
        assert!(error.to_string().contains("`scale`"), "{error}");
        let error = call(
            &mut state,
            "scene.transaction",
            json!({
                "expect_revision": 1,
                "ops": [
                    { "op": "object.update", "args": { "id": "plate", "config": { "color": "#aaaaaa" } } },
                    { "op": "object.update", "args": { "id": "plate", "config": { "color": "#334155" } } },
                ],
            }),
        )
        .unwrap_err();
        assert!(matches!(error, ToolError::BadArguments { .. }), "{error}");
        assert_eq!(state.revision(), 1, "nothing above was a revision");
        assert_eq!(state.edits(), 0);
    }

    #[test]
    fn the_same_revision_replays_to_the_same_digest() {
        // The same (document, operation) a hundred times: one digest.
        let mut digests = Vec::new();
        for _ in 0..100 {
            let mut state = state();
            call(
                &mut state,
                "object.update",
                json!({ "id": "plate", "config": { "color": "#58a6ff" }, "expect_revision": 1 }),
            )
            .unwrap();
            digests.push(state.digest());
        }
        digests.dedup();
        assert_eq!(digests.len(), 1, "one digest for one document");

        // And an undo lands on the digest the earlier revision had.
        let mut state = state();
        let first = state.digest();
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#58a6ff" }, "expect_revision": 1 }),
        )
        .unwrap();
        assert_ne!(state.digest(), first);
        let undone = call(&mut state, "scene.history", json!({ "op": "undo" })).unwrap();
        assert_eq!(undone["revision"], 1);
        assert_eq!(state.digest(), first, "an undo lands where it said");
        assert_eq!(
            state.edits(),
            2,
            "a step through the history is a change the window must show"
        );
        let redone = call(&mut state, "scene.history", json!({ "op": "redo" })).unwrap();
        assert_eq!(redone["revision"], 2);
        assert_ne!(state.digest(), first);
        assert_eq!(state.edits(), 3);
        // Listing is a read.
        call(&mut state, "scene.history", json!({ "op": "list" })).unwrap();
        assert_eq!(state.edits(), 3);
    }

    #[test]
    fn a_transaction_is_all_or_nothing_and_costs_one_revision() {
        let mut state = state();
        let before = state.revision();
        let committed = call(
            &mut state,
            "scene.transaction",
            json!({
                "expect_revision": before,
                "ops": [
                    { "op": "object.update", "args": { "id": "plate", "config": { "color": "#111111" } } },
                    { "op": "object.spawn", "args": { "id": "third", "kind": "ui.text", "config": { "text": "x" } } },
                ],
            }),
        )
        .unwrap();
        assert_eq!(committed["applied"], 2);
        assert_eq!(state.revision(), before + 1, "one revision, not two");
        let ids: Vec<String> = state.objects().map(|node| node.id.clone()).collect();
        assert!(ids.contains(&"third".to_owned()), "{ids:?}");

        // A batch whose last operation is refused leaves nothing behind.
        let revision = state.revision();
        let digest = state.digest();
        let refused = call(
            &mut state,
            "scene.transaction",
            json!({
                "expect_revision": revision,
                "ops": [
                    { "op": "object.update", "args": { "id": "plate", "config": { "color": "#222222" } } },
                    { "op": "object.update", "args": { "id": "plate", "config": { "invented": 1 } } },
                ],
            }),
        )
        .unwrap_err();
        assert!(
            matches!(refused, ToolError::NotPaintable { .. }),
            "{refused}"
        );
        assert_eq!(state.revision(), revision);
        assert_eq!(state.digest(), digest);

        // A batch whose last operation does not parse leaves nothing behind
        // either: each operation is read by its verb's own rules.
        for last in [
            json!({ "op": "object.update", "args": { "transform": { "y": 1.0 } } }),
            json!({ "op": "object.update", "args": { "id": "plate", "transform": { "w": 1.0 } } }),
            json!({ "op": "object.update", "args": { "id": "plate", "config": "red" } }),
            json!({ "op": "object.update", "args": { "id": "plate", "transform": {} } }),
            json!({ "op": "object.spawn", "args": { "kind": "ui.text" } }),
            json!({ "op": "object.destroy", "args": { "id": "plate", "confirm_token": "yes" } }),
        ] {
            let error = call(
                &mut state,
                "scene.transaction",
                json!({
                    "expect_revision": revision,
                    "ops": [
                        { "op": "object.update", "args": { "id": "plate", "config": { "color": "#222222" } } },
                        last,
                    ],
                }),
            )
            .unwrap_err();
            assert!(
                matches!(
                    error,
                    ToolError::BadArguments { .. }
                        | ToolError::NotPaintable { .. }
                        | ToolError::NeedsConfirmation { .. }
                ),
                "{last}: {error}"
            );
            assert_eq!(state.digest(), digest, "{last}");
        }
    }

    #[test]
    fn a_diff_says_which_objects_and_which_keys() {
        let mut state = state();
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#58a6ff" }, "expect_revision": 1 }),
        )
        .unwrap();
        call(
            &mut state,
            "object.spawn",
            json!({ "id": "third", "kind": "ui.text", "config": { "text": "x" }, "expect_revision": 2 }),
        )
        .unwrap();
        let diff = call(
            &mut state,
            "scene.diff",
            json!({ "from_revision": 1, "to_revision": 3 }),
        )
        .unwrap();
        assert_eq!(diff["added"], json!(["third"]));
        assert_eq!(diff["changed"][0]["id"], "plate");
        assert_eq!(diff["changed"][0]["keys"], json!(["config.color"]));
        assert_eq!(diff["removed"], json!([]));
    }

    #[test]
    fn a_query_answers_with_fields_not_geometry() {
        let mut state = state();
        let found = call(&mut state, "object.query", json!({ "kind": "ui.text" })).unwrap();
        let objects = found["objects"].as_array().unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0]["id"], "label");
        assert!(objects[0].get("config").is_some());
        // One is all there is, so a limit of one returns the same.
        let limited = call(&mut state, "object.query", json!({ "limit": 1 })).unwrap();
        assert_eq!(limited["objects"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn a_write_after_an_undo_starts_a_new_line_of_history() {
        let mut state = state();
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#111111" }, "expect_revision": 1 }),
        )
        .unwrap();
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#222222" }, "expect_revision": 2 }),
        )
        .unwrap();
        assert_eq!(state.revisions(), [1, 2, 3]);
        // Back to revision 2, then write: the branch that was undone is gone,
        // rather than being resurrected by a later redo.
        call(&mut state, "scene.history", json!({ "op": "undo" })).unwrap();
        assert_eq!(state.revision(), 2);
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "color": "#333333" }, "expect_revision": 2 }),
        )
        .unwrap();
        assert_eq!(state.revisions(), [1, 2, 3], "no fourth revision appears");
        let redo = call(&mut state, "scene.history", json!({ "op": "redo" })).unwrap_err();
        assert!(matches!(redo, ToolError::NoSuchRevision { .. }), "{redo}");
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["config"]["color"], "#333333");
    }

    #[test]
    fn a_float_keeps_its_fraction_when_it_crosses_into_the_document() {
        let mut state = state();
        // `size` is a pair of floats in the document; a patch through the
        // surface must not round them to integers on the way in.
        call(
            &mut state,
            "object.update",
            json!({ "id": "plate", "config": { "size": [100.5, 50.25] }, "expect_revision": 1 }),
        )
        .unwrap();
        let plate = call(&mut state, "object.get", json!({ "id": "plate" })).unwrap();
        assert_eq!(plate["config"]["size"], json!([100.5, 50.25]));
    }

    #[test]
    fn a_spawned_object_is_what_its_kind_makes_of_it() {
        let mut state = state();
        call(
            &mut state,
            "object.spawn",
            json!({
                "id": "note",
                "kind": "ui.text",
                "config": { "text": "new here" },
                "transform": { "y": 3.0 },
                "expect_revision": 1,
            }),
        )
        .unwrap();
        let note = call(&mut state, "object.get", json!({ "id": "note" })).unwrap();
        assert_eq!(
            note["transform"],
            json!({ "x": 0.0, "y": 3.0, "z": 0.0 }),
            "a new object has no position to keep"
        );
        assert_eq!(note["config"]["text"], "new here");
        // The same id twice is not a second object.
        let again = call(
            &mut state,
            "object.spawn",
            json!({ "id": "note", "kind": "ui.text", "expect_revision": 2 }),
        )
        .unwrap_err();
        assert!(matches!(again, ToolError::NotPaintable { .. }), "{again}");
    }

    #[test]
    fn a_destroyed_parent_takes_its_children_and_the_diff_says_so() {
        let nested = "schema = 1\nid = \"g\"\n\n[[nodes]]\nid = \"group\"\nkind = \"ui.node\"\n  [[nodes.children]]\n  id = \"label\"\n  kind = \"ui.text\"\n  [nodes.children.config]\n  text = \"x\"\n\n[[nodes]]\nid = \"other\"\nkind = \"ui.node\"\n";
        let mut state = SceneState::new(SceneDocument::from_text(nested).unwrap());
        call(
            &mut state,
            "object.destroy",
            json!({ "id": "group", "expect_revision": 1, "confirm_token": "confirm" }),
        )
        .unwrap();
        let diff = call(
            &mut state,
            "scene.diff",
            json!({ "from_revision": 1, "to_revision": 2 }),
        )
        .unwrap();
        let removed = diff["removed"].as_array().unwrap();
        assert!(removed.iter().any(|id| id == "group"), "{diff}");
        assert!(
            removed.iter().any(|id| id == "label"),
            "the child went with its parent, so the diff must say so: {diff}"
        );
    }

    #[test]
    fn an_unknown_tool_is_named_rather_than_guessed_at() {
        let mut state = state();
        let error = call(&mut state, "object.teleport", json!({})).unwrap_err();
        assert!(matches!(error, ToolError::NoSuchTool { .. }), "{error}");
        // A required argument that is missing is also named.
        let error = call(&mut state, "object.get", json!({})).unwrap_err();
        assert!(matches!(error, ToolError::BadArguments { .. }), "{error}");
    }

    /// A scene with two offscreen cameras, so a shot can be asked for an eye
    /// the scene names and one it does not.
    const WITH_CAMERAS: &str = r##"
schema = 1
id = "stereo"

[camera]
mode = "3d"
position = [0.0, 0.0, 5.0]
look_at = [0.0, 0.0, 0.0]

[[cameras]]
id = "left"
mode = "3d"
width = 320
height = 200

[[cameras]]
id = "right"
mode = "3d"
width = 200
height = 320

[[nodes]]
id = "plate"
kind = "shape.rect"
[nodes.config]
size = [10.0, 10.0]
"##;

    /// A shooter that needs no renderer: it answers a picture of its own,
    /// and the test's assertions are about what the verb does with it.
    struct StubShooter {
        png: Vec<u8>,
        width: u32,
        height: u32,
    }

    impl StubShooter {
        fn stub() -> Arc<dyn ShotShooter> {
            Arc::new(Self {
                // One honest PNG: the 8-byte signature every PNG starts
                // with, so a test that decodes can tell bytes from noise.
                png: vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A],
                width: 4,
                height: 2,
            })
        }
    }

    impl ShotShooter for StubShooter {
        fn shoot(
            &self,
            _document: &SceneDocument,
            _camera: Option<&str>,
            _at: Option<f64>,
            out_path: &str,
        ) -> Result<ShotImage, String> {
            Ok(ShotImage {
                png: self.png.clone(),
                width: self.width,
                height: self.height,
                out_path: format!("/stub/{out_path}"),
            })
        }
    }

    fn shot_state() -> SceneState {
        let mut state = state();
        state.set_shooter(StubShooter::stub());
        state
    }

    /// A shooter that remembers what it was asked for, so a test can pin what
    /// the verb hands over — the camera, the instant, the name.
    type Asked = (Option<String>, Option<f64>, String);

    struct RecordingShooter {
        asked: std::sync::Mutex<Vec<Asked>>,
    }

    impl ShotShooter for RecordingShooter {
        fn shoot(
            &self,
            _document: &SceneDocument,
            camera: Option<&str>,
            at: Option<f64>,
            out_path: &str,
        ) -> Result<ShotImage, String> {
            if let Ok(mut asked) = self.asked.lock() {
                asked.push((camera.map(ToOwned::to_owned), at, out_path.to_owned()));
            }
            Ok(ShotImage {
                png: vec![0],
                width: 1,
                height: 1,
                out_path: out_path.to_owned(),
            })
        }
    }

    #[test]
    fn a_shot_hands_the_camera_and_the_instant_and_the_name_to_the_shooter() {
        let mut state = SceneState::new(SceneDocument::parse(WITH_CAMERAS).unwrap());
        let shooter = Arc::new(RecordingShooter {
            asked: std::sync::Mutex::new(Vec::new()),
        });
        state.set_shooter(Arc::clone(&shooter) as Arc<dyn ShotShooter>);
        call(
            &mut state,
            "scene.shot",
            json!({ "camera": "left", "at": 1.5, "out_path": "still.png" }),
        )
        .unwrap();
        // Unnamed and unpinned: the eye and the instant are the shooter's
        // to know about, not the answer's to invent.
        call(&mut state, "scene.shot", json!({})).unwrap();
        assert_eq!(
            shooter.asked.lock().unwrap().clone(),
            vec![
                (Some("left".to_owned()), Some(1.5), "still.png".to_owned()),
                (None, None, "shot-0.png".to_owned()),
            ]
        );
    }

    #[test]
    fn a_shot_answers_the_digest_of_its_picture_and_inlines_nothing_by_default() {
        let mut state = shot_state();
        let shot = call(&mut state, "scene.shot", json!({})).unwrap();
        assert_eq!(shot["revision"], 1);
        assert_eq!(shot["scene_digest"], state.digest());
        assert_eq!(shot["camera"], serde_json::Value::Null);
        assert_eq!(shot["at"], 0.0);
        assert_eq!(shot["mime"], "image/png");
        assert_eq!(shot["width"], 4);
        assert_eq!(shot["height"], 2);
        assert_eq!(shot["bytes"], 8);
        assert_eq!(shot["out_path"], "/stub/shot-0.png");
        // The digest names the picture's bytes: sha256 of exactly what the
        // shooter answered, spelled with the algorithm's own name.
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update([0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
        let expected = format!("sha256:{:x}", hasher.finalize());
        assert_eq!(shot["shot_digest"], expected);
        // Inline is a request, not a default: the answer carries no picture,
        // because every picture in a transcript is one a reader must skip.
        assert!(
            shot.get("png_b64").is_none(),
            "a shot that was not asked to inline carries no picture: {shot}"
        );
    }

    #[test]
    fn the_same_camera_and_time_shot_twice_hashes_the_same() {
        let mut state = SceneState::new(SceneDocument::parse(WITH_CAMERAS).unwrap());
        state.set_shooter(StubShooter::stub());
        let arguments = json!({ "camera": "left", "at": 2.5 });
        let first = call(&mut state, "scene.shot", arguments.clone()).unwrap();
        let second = call(&mut state, "scene.shot", arguments).unwrap();
        assert_eq!(first["shot_digest"], second["shot_digest"]);
    }

    #[test]
    fn a_shot_asked_to_inline_answers_the_picture_it_hashed() {
        let mut state = shot_state();
        let shot = call(&mut state, "scene.shot", json!({ "inline": true })).unwrap();
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let decoded = STANDARD.decode(shot["png_b64"].as_str().unwrap()).unwrap();
        let spelled = shot["shot_digest"].as_str().unwrap();
        let hex = spelled.strip_prefix("sha256:").unwrap();
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(&decoded);
        assert_eq!(&format!("{:x}", hasher.finalize()), hex);
    }

    #[test]
    fn an_unknown_camera_is_named_with_the_ones_the_scene_has() {
        let mut state = SceneState::new(SceneDocument::parse(WITH_CAMERAS).unwrap());
        state.set_shooter(StubShooter::stub());
        let error = call(&mut state, "scene.shot", json!({ "camera": "nope" })).unwrap_err();
        let spelled = error.to_string();
        assert!(spelled.contains("no camera has id `nope`"), "{spelled}");
        // The ids the scene does carry, so a model can correct itself
        // without a second round trip.
        assert!(
            spelled.contains("left") && spelled.contains("right"),
            "{spelled}"
        );
    }

    #[test]
    fn a_shot_against_a_digest_the_scene_is_past_refuses() {
        let mut state = shot_state();
        let error = call(
            &mut state,
            "scene.shot",
            json!({ "expect_digest": "0000000000000000000000000000000000000000000000000000000000000000" }),
        )
        .unwrap_err();
        let spelled = error.to_string();
        assert!(spelled.contains("000000"), "{spelled}");
        assert!(spelled.contains(&state.digest()), "{spelled}");
    }

    #[test]
    fn a_shot_at_a_time_no_clock_can_stand_at_refuses() {
        // The helper is what the verb asks; a JSON number cannot carry a
        // non-finite float, so the refusal is tested where it is decided.
        let error = pinned_time(Some(f64::NAN)).unwrap_err();
        assert!(error.to_string().contains("cannot be pinned"), "{error}");
        let error = pinned_time(Some(f64::INFINITY)).unwrap_err();
        assert!(error.to_string().contains("cannot be pinned"), "{error}");
        // A finite time pins, and no time at all is the timeline's start.
        assert_eq!(pinned_time(Some(1.5)).unwrap(), Some(1.5));
        assert_eq!(pinned_time(None).unwrap(), None);
    }

    #[test]
    fn a_shot_names_itself_by_its_instant_when_no_name_is_given() {
        assert_eq!(shot_out_path(None, Some(2.5)).unwrap(), "shot-2.5.png");
        assert_eq!(shot_out_path(None, None).unwrap(), "shot-0.png");
    }

    #[test]
    fn a_shot_name_that_cannot_be_one_file_beside_the_scene_refuses() {
        for broken in [
            "shot.bmp",
            "shot",
            "no/such/dir/shot.png",
            "../shot.png",
            "/absolute/shot.png",
            "sub\\shot.png",
            ".",
            "..",
            "",
        ] {
            let error = shot_out_path(Some(broken), None).unwrap_err();
            assert!(
                matches!(error, ToolError::BadOutPath { .. }),
                "{broken:?} should refuse, gave {error}"
            );
        }
        // The one format this surface writes, spelled either way, is a name.
        assert_eq!(shot_out_path(Some("still.PNG"), None).unwrap(), "still.PNG");
    }

    #[test]
    fn a_shot_without_a_renderer_refuses_rather_than_pretends() {
        let mut state = state();
        let error = call(&mut state, "scene.shot", json!({})).unwrap_err();
        assert!(matches!(error, ToolError::NoShooter), "{error}");
        assert_eq!(
            error.to_string(),
            "a shot needs a renderer, and this scene was opened without one"
        );
    }

    #[test]
    fn describe_lists_the_cameras_the_scene_names() {
        let mut state = SceneState::new(SceneDocument::parse(WITH_CAMERAS).unwrap());
        let described = call(&mut state, "scene.describe", json!({})).unwrap();
        assert_eq!(
            described["cameras"],
            json!([
                { "id": "left", "width": 320, "height": 200, "mode": "ThreeD" },
                { "id": "right", "width": 200, "height": 320, "mode": "ThreeD" },
            ]),
            "{described}",
        );
    }

    #[test]
    fn describe_of_a_scene_without_cameras_answers_what_it_always_answered() {
        // Golden, not a spot check: the whole answer. A client written
        // before the `cameras` key keeps reading the fields it read; the one
        // new key is an empty list where a scene names no camera.
        let mut state = state();
        let described = call(&mut state, "scene.describe", json!({})).unwrap();
        assert_eq!(
            described,
            json!({
                "id": "demo",
                "revision": 1,
                "digest": state.digest(),
                "digest_algorithm": "sha256",
                "objects": 2,
                "camera": serde_json::Value::Null,
                "cameras": [],
            }),
        );
    }

    #[test]
    fn a_query_by_id_answers_one_object_and_refuses_one_that_is_not_there() {
        let mut state = state();
        let found = call(&mut state, "object.query", json!({ "id": "plate" })).unwrap();
        let objects = found["objects"].as_array().unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0]["id"], "plate");
        // An id that names nothing is object.get's refusal, not an empty
        // answer: the caller asked for one object.
        let error = call(&mut state, "object.query", json!({ "id": "nope" })).unwrap_err();
        assert!(
            matches!(&error, ToolError::NoSuchObject { id } if id == "nope"),
            "{error}",
        );
        // A kind beside the id still filters: an id plus a kind it does not
        // wear is an empty answer, the same filter the kind has always been.
        let empty = call(
            &mut state,
            "object.query",
            json!({ "id": "plate", "kind": "ui.text" }),
        )
        .unwrap();
        assert_eq!(empty["objects"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn a_shot_never_moves_the_revision() {
        let mut state = shot_state();
        call(&mut state, "scene.shot", json!({ "inline": true })).unwrap();
        call(&mut state, "scene.shot", json!({})).unwrap();
        assert_eq!(state.revision(), 1);
        assert_eq!(state.edits(), 0);
        assert!(state.changes().is_empty());
    }
}
