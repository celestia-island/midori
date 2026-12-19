//! The `anim.track` / `anim.vector` / `anim.rotation` nodes, resolved into a
//! lookup the draw list can ask: given a node id and a clock, where is it?
//!
//! The maths are `midori-anim-core`'s. This module is the join: it parses the
//! track nodes out of the document once, and answers `pose_of` for the
//! frame being built. Until this existed the web renderer answered `None` for
//! every node — the clock was 0 and no curve was read, which is why a scene
//! with a track drew its first key and never moved.
//!
//! A rotation is not three axes: `anim.rotation` gives the whole orientation
//! as a quaternion and is slerped, so it answers a fourth part of the pose
//! (`orientation`) that replaces the Euler one whole, the way the native
//! renderer writes rotations last over whatever the Euler path wrote.
//!
//! Every lookup takes a [`Clock`]: elapsed seconds, and the number of the frame
//! being drawn. A track written with `clock = "frame"` reads the latter.
//!
//! A track may name a `state`, and the document's `anim.fsm` says how much of
//! each state is playing at a moment: the track's share is its weight times its
//! state's, so the switch between two states is a cross-fade rather than a
//! snap (`scenes/anim/gait.toml`).

#![forbid(unsafe_code)]

use midori_anim_core::{
    Axis, Interpolation, Machine, MachineConfig, Mode, Property, Quaternion, RotationConfig,
    RotationTrack, TrackClock, TrackConfig, VectorTrack, at_time_with, blend_rotations, normalise,
    quaternion_of,
};
use midori_scene::{SceneDocument, parse_config};

use std::collections::BTreeMap;

/// One track, ready to be read at a time.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone)]
pub struct Track {
    pub target: String,
    pub property: Property,
    pub axis: Axis,
    pub interpolation: Interpolation,
    pub mode: Mode,
    pub clock: TrackClock,
    /// Scalar keys (`[seconds, value]`) for an `anim.track`.
    pub keys: Vec<[f64; 2]>,
    /// Three-axis keys (`[seconds, x, y, z]`) for an `anim.vector`. The three
    /// axes are one weight: a vector track always moves all of them by the same
    /// share, which is the whole point of the kind (two scalar tracks can move
    /// three axes too — what they cannot do is make the axes take one share).
    pub vector: Option<VectorTrack>,
    /// The quaternion keys (`[seconds, x, y, z, w]`) of an `anim.rotation`,
    /// normalised once here as the native plugin does at mount. A rotation
    /// track answers none of the three Euler axes: it speaks for the whole
    /// orientation, and `scene` lets it win over the Euler answer.
    pub rotation: Option<RotationTrack>,
    /// The state of the machine this track only plays in. `None` plays
    /// whatever the machine is doing; with one, the track's share is its
    /// `weight` times the machine's weight for that state, so a cross-fade
    /// is a blend rather than a snap.
    pub state: Option<String>,
    pub weight: f64,
}

/// Where a node stands without any track, per axis.
///
/// A track that moves one axis must not zero the other two: `scene::frame`
/// writes each transform part from what `pose_at` answers, so a `[x, 0,
/// 0]` answer for a node placed at `y = 1.4` would drop it onto the ground. The
/// still position is the base, and only the tracked axes are overwritten.
#[derive(Debug, Clone, Copy)]
struct Base {
    position: [f64; 3],
    /// Intrinsic x-y-z Euler radians, as the document writes them.
    rotate: [f64; 3],
    scale: [f64; 3],
}

impl Default for Base {
    /// A node with no `[nodes.transform]` stands at the origin, unrotated, at
    /// **unit** scale — the native renderer's `Transform::default()`. Deriving
    /// `Default` would give scale `[0.0; 3]`, and a node with only an x scale
    /// track would answer `Some([v, 0, 0])`: the model collapses to a plane and
    /// disappears. Measured by both the adversarial and the mutation seat.
    fn default() -> Self {
        Base {
            position: [0.0; 3],
            rotate: [0.0; 3],
            scale: [1.0; 3],
        }
    }
}

/// What a node looks like at one instant: the three parts of its transform a
/// track can move, and the one orientation an `anim.rotation` slerps. `None`
/// in a field means no track speaks for it, and the document's own
/// `[nodes.transform]` value stands.
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    pub position: Option<[f64; 3]>,
    pub rotate: Option<[f64; 3]>,
    pub scale: Option<[f64; 3]>,
    /// The whole orientation, `x, y, z, w`, unit length, from the
    /// `anim.rotation` tracks on the node (slerped together by weight). When
    /// this is `Some` it replaces `rotate`: a node carries one orientation,
    /// and the native renderer writes the slerped answer last.
    pub orientation: Option<Quaternion>,
}

impl Pose {
    /// No track speaks for any part of the transform: the document's own
    /// `[nodes.transform]` stands.
    pub const STILL: Pose = Pose {
        position: None,
        rotate: None,
        scale: None,
        orientation: None,
    };
}

/// The two clocks a track can read, as one value the lookup takes.
///
/// `seconds` is elapsed scene time and `frame` is the number of the frame
/// being drawn, counted from the start of the timeline — the first drawn frame
/// is 0, as the native windowed lane counts it (`SceneFrame::advance` runs
/// after animation has read the frame). Most tracks read seconds; a track
/// written with `clock = "frame"` reads the frame, which is not a rate in
/// disguise: a 120 Hz display reaches frame 120 in one second, and a
/// frame-clocked reference animation goes twice as far in the same second.
///
/// A bare `f64` is seconds on the reference rate, 60 frames a second
/// (`WindowSpec::frames_per_second` when the document writes none) — the frame
/// a still of that instant is drawn at. The browser loop never uses that
/// conversion: it counts the frames it really drew.
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Clock {
    pub seconds: f64,
    pub frame: f64,
}

/// The reference rate when a document writes no `frame_rate`: 60.
pub const REFERENCE_FRAMES_PER_SECOND: f64 = 60.0;

impl Clock {
    /// The frame a still of `seconds` is drawn at under `frames_per_second`
    /// — the native lane's `SceneFrame::at_seconds`.
    pub fn at_seconds(seconds: f64, frames_per_second: f64) -> Clock {
        Clock {
            seconds,
            frame: seconds * frames_per_second,
        }
    }
}

impl From<f64> for Clock {
    /// Seconds on the reference rate.
    fn from(seconds: f64) -> Self {
        Clock::at_seconds(seconds, REFERENCE_FRAMES_PER_SECOND)
    }
}

/// What the document says moves, parsed once.
#[derive(Debug, Clone, Default)]
pub struct Tracks {
    tracks: Vec<Track>,
    bases: std::collections::BTreeMap<String, Base>,
    /// The document's `anim.fsm`, if it carries one: the states and the fades
    /// between them that a track's `state` is weighed against.
    machine: Option<Machine>,
    /// The ids of the document's own nodes. A `model.gltf`'s joints are not
    /// document nodes, and native's anim plugin can only address document
    /// nodes: a pose whose name a document node claims belongs to that node,
    /// not to a joint that happens to share its name (`pose_at_joint`).
    document_nodes: std::collections::BTreeSet<String>,
}

impl Tracks {
    /// Every `anim.track`, `anim.vector` and `anim.rotation` in the document,
    /// in document order. A node whose
    /// config does not parse is skipped rather than failing the scene: the
    /// native renderer refuses it at mount time, and a browser that refused to
    /// draw anything over one bad track would be a worse answer than drawing
    /// the still scene.
    pub fn of(doc: &SceneDocument) -> Tracks {
        let mut tracks = Vec::new();
        let mut bases = std::collections::BTreeMap::new();
        let mut machine = None;
        let mut document_nodes = std::collections::BTreeSet::new();
        for node in doc.walk() {
            document_nodes.insert(node.id.clone());
            if let Some(transform) = node.transform.as_ref() {
                bases.insert(
                    node.id.clone(),
                    Base {
                        position: [transform.x as f64, transform.y as f64, transform.z as f64],
                        rotate: [
                            transform.rotate[0] as f64,
                            transform.rotate[1] as f64,
                            transform.rotate[2] as f64,
                        ],
                        scale: [
                            transform.scale[0] as f64,
                            transform.scale[1] as f64,
                            transform.scale[2] as f64,
                        ],
                    },
                );
            }
            if node.kind == "anim.track" {
                let Ok(config) = parse_config::<TrackConfig>(node) else {
                    continue;
                };
                // `check` is what the native renderer runs at mount: it refuses
                // empty keys, keys out of order, non-finite values, an empty
                // target, a target that is the track itself, and a weight that is
                // negative or not a number. A browser that skipped it read a
                // `keys = []` track as the value 0 and dropped the node onto the
                // origin — measured.
                if config.check(node).is_err() {
                    continue;
                }
                tracks.push(Track {
                    target: config.target,
                    property: config.property,
                    axis: config.axis,
                    interpolation: config.interpolation,
                    mode: config.mode,
                    clock: config.clock,
                    keys: config.keys,
                    vector: None,
                    rotation: None,
                    state: config.state,
                    weight: config.weight,
                });
            } else if node.kind == "anim.vector" {
                let Ok(config) = parse_config::<midori_anim_core::VectorConfig>(node) else {
                    continue;
                };
                if config.check(node).is_err() {
                    continue;
                }
                // One track, three axes, ONE weight: `blend` answers the same
                // share for every axis, which is what keeps a vector from
                // becoming three scalars that can be weighted apart.
                // The Track's own fields mirror the vector's so the blend can
                // filter by target/property without reaching into the Option.
                let tracks_state = config.state.clone();
                let vector = VectorTrack {
                    target: config.target.clone(),
                    property: config.property,
                    clock: config.clock,
                    interpolation: config.interpolation,
                    keys: config.keys,
                    mode: config.mode,
                    weight: config.weight,
                    state: config.state,
                };
                tracks.push(Track {
                    target: config.target,
                    property: config.property,
                    axis: Axis::X,
                    interpolation: config.interpolation,
                    mode: config.mode,
                    clock: config.clock,
                    keys: Vec::new(),
                    vector: Some(vector),
                    rotation: None,
                    state: tracks_state,
                    weight: config.weight,
                });
            } else if node.kind == "anim.rotation" {
                let Ok(config) = parse_config::<RotationConfig>(node) else {
                    continue;
                };
                if config.check(node).is_err() {
                    continue;
                }
                // Normalised once here rather than every frame, as the native
                // plugin does at mount: a document may write an unnormalised
                // rotation (only the all-zeros one is refused), and slerp's
                // thresholds assume unit length.
                let keys: Vec<[f64; 5]> = config
                    .keys
                    .into_iter()
                    .map(|key| {
                        let q = normalise(quaternion_of(&key));
                        [key[0], q[0], q[1], q[2], q[3]]
                    })
                    .collect();
                let tracks_state = config.state.clone();
                tracks.push(Track {
                    target: config.target.clone(),
                    // The property is Rotation, so the translation predicates
                    // do not count a turn; `blend` skips this track by its
                    // `rotation` field rather than by property or axis.
                    property: Property::Rotation,
                    axis: Axis::X,
                    interpolation: config.interpolation,
                    mode: config.mode,
                    clock: config.clock,
                    keys: Vec::new(),
                    vector: None,
                    rotation: Some(RotationTrack {
                        target: config.target,
                        clock: config.clock,
                        interpolation: config.interpolation,
                        keys,
                        mode: config.mode,
                        weight: config.weight,
                        state: config.state,
                    }),
                    state: tracks_state,
                    weight: config.weight,
                });
            } else if node.kind == "anim.fsm" {
                let Ok(config) = parse_config::<MachineConfig>(node) else {
                    continue;
                };
                if config.check(node).is_err() {
                    continue;
                }
                // One machine per scene: a second one would make "which state
                // are we in" a question with two answers. The native mount
                // refuses the document; this reader keeps the first, as the
                // native system reads the first and does not care that there
                // is only one.
                if machine.is_none() {
                    machine = Some(Machine {
                        keys: config.keys,
                        fade: config.fade,
                    });
                }
            }
        }
        Tracks {
            tracks,
            bases,
            machine,
            document_nodes,
        }
    }

    /// How many tracks the document carries.
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether the document carries no tracks at all.
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Where `node` stands at `seconds`, from whichever of its three transform
    /// parts a track speaks for. A part no track moves is `None`, so `scene`
    /// keeps the value `[nodes.transform]` wrote — the same rule the native
    /// renderer's `if let Some(value) = blend(..)` follows per axis.
    ///
    /// Tracks on the same node, property and axis are **blended** the way the
    /// native renderer blends them: the weighted mean of what each says, so half
    /// walking and half running is a real answer rather than whichever track
    /// came first. A track with no weight says nothing.
    ///
    /// One difference from native, measured by the adversarial seat: native
    /// reads its Euler basis back from the mounted quaternion
    /// (`rotation.to_euler(XYZ)`), while this reader starts from the document's
    /// own `[rx, ry, rz]`. The two agree while the document's y rotation stays
    /// strictly inside ±π/2 and away from gimbal lock; at ±π/2 itself `to_euler`
    /// switches branch (the seat measured a 0.36 difference on `y = π/2` and
    /// none at all on x or z wrapping past ±π, which is the same rotation
    /// spelled another way). Every scene in the repository with a rotation
    /// track sits inside the agreeing range.
    pub fn pose_at(&self, node: &str, at: impl Into<Clock>) -> Pose {
        let at = at.into();
        let states = self.weights_at(at.seconds);
        let base = self.bases.get(node).copied().unwrap_or_default();
        Pose {
            position: self.blend_axes(node, Property::Position, base.position, at, &states),
            rotate: self.blend_axes(node, Property::Rotation, base.rotate, at, &states),
            scale: self.blend_axes(node, Property::Scale, base.scale, at, &states),
            orientation: self.orientation_with(node, at, &states),
        }
    }

    /// The pose a JOINT of the fetched glb takes at `at`: the same lookup as
    /// [`Tracks::pose_at`], except that a name a document node claims answers
    /// the still pose.
    ///
    /// Native's anim plugin can only address document nodes, so a track whose
    /// target is a document node id moves that node and nothing else. A joint
    /// is not a document node; letting such a track move a same-named joint as
    /// well would make one document mean different things in the two
    /// renderers. A joint whose name no document node claims does follow a
    /// track — a capability this renderer has and native does not yet, pinned
    /// here rather than left to chance.
    ///
    /// MUT:joint-shares-the-document-namespace — dropping the `contains` guard
    /// reds `a_track_naming_a_document_node_leaves_a_joint_of_that_name_alone`.
    pub fn pose_at_joint(&self, joint: &str, at: impl Into<Clock>) -> Pose {
        if self.document_nodes.contains(joint) {
            return Pose::STILL;
        }
        self.pose_at(joint, at)
    }

    /// The machine's weight for every state at `seconds` — one state at full
    /// strength, two of them part-way through a fade, the sum always one, and
    /// nothing when the document has no machine. A track's share is its
    /// `weight` times its state's, which is what the native system multiplies.
    pub fn weights_at(&self, seconds: f64) -> BTreeMap<String, f32> {
        self.machine
            .as_ref()
            .map(|machine| machine.weights_at(seconds))
            .unwrap_or_default()
    }

    /// The state playing at `seconds`: the one at full strength. `None` when
    /// the document has no machine, which the page reads as an empty
    /// `data-state`.
    pub fn state_at(&self, seconds: f64) -> Option<&str> {
        self.machine
            .as_ref()
            .and_then(|machine| machine.state_at(seconds))
    }

    /// A track's share at this instant: its weight times its state's, and
    /// nothing for a state the machine does not know (the native mount refuses
    /// such a document; at run time its lookup answers zero, and so does this).
    fn share_of(&self, track: &Track, states: &BTreeMap<String, f32>) -> f64 {
        let by_state = match &track.state {
            None => 1.0,
            Some(name) => f64::from(states.get(name).copied().unwrap_or(0.0)),
        };
        track.weight * by_state
    }

    /// The orientation the `anim.rotation` tracks on `node` slerp to at
    /// `seconds`, or `None` when no rotation track speaks for it. Several are
    /// slerped one after another by weight (`blend_rotations`), never averaged
    /// component-wise: a mean of two unit quaternions is shorter and turns the
    /// picture by an angle nobody asked for.
    pub fn orientation_at(&self, node: &str, at: impl Into<Clock>) -> Option<Quaternion> {
        let at = at.into();
        self.orientation_with(node, at, &self.weights_at(at.seconds))
    }

    /// `orientation_at` with the machine's weights already in hand.
    fn orientation_with(
        &self,
        node: &str,
        at: Clock,
        states: &BTreeMap<String, f32>,
    ) -> Option<Quaternion> {
        let mut contributions = Vec::new();
        for track in &self.tracks {
            let Some(rotation) = &track.rotation else {
                continue;
            };
            if track.target != node {
                continue;
            }
            let share = self.share_of(track, states);
            if share <= 0.0 {
                continue;
            }
            let t = clock_of(track.clock, &at);
            contributions.push((rotation.value_at(t), share));
        }
        blend_rotations(&contributions)
    }

    /// One transform part, blended axis by axis over `base`. `None` when no
    /// track moves any of its three axes.
    fn blend_axes(
        &self,
        node: &str,
        property: Property,
        base: [f64; 3],
        at: Clock,
        states: &BTreeMap<String, f32>,
    ) -> Option<[f64; 3]> {
        let mut out = base;
        let mut any = false;
        for (index, axis) in [Axis::X, Axis::Y, Axis::Z].iter().enumerate() {
            if let Some(value) = self.blend(node, property, *axis, at, states) {
                out[index] = value;
                any = true;
            }
        }
        any.then_some(out)
    }

    /// The translation alone, for the callers that only ask for that part.
    pub fn position_at(&self, node: &str, at: impl Into<Clock>) -> Option<[f64; 3]> {
        self.pose_at(node, at).position
    }

    /// How many tracks move a translation — the ones `data-track` speaks for.
    /// A track that only plays in a state counts: whether it is playing is a
    /// question about the clock, and the page asks it of `data-track` itself.
    ///
    /// Not `len()`: a scene whose only track turns or grows its model has tracks
    /// and no position to report, so a page comparing `data-track` against the
    /// total would call a working rotation track broken (measured on
    /// `scenes/cube-turn.toml`).
    pub fn translation_tracks(&self) -> usize {
        // The same filter `blend` applies: a track that carries no weight is
        // skipped there (`weight <= 0.0`), so counting it here would make the
        // page's "how many can answer" disagree with "how many did" — a
        // `weight = 0.0` translation track passes `check` and answers nothing,
        // which the adversarial seat measured as a false failure in the lane.
        self.tracks
            .iter()
            .filter(|t| t.property == Property::Position && t.weight > 0.0)
            .count()
    }

    /// The position of the first node a translation track moves, at `seconds`,
    /// for the page to read. `None` when no track moves a translation — a still
    /// scene, or one whose only tracks turn or scale — which is what lets a page
    /// tell "nothing moves" from "the clock is not running".
    ///
    /// The probe uses this: `data-clock` proves the clock runs, but not that it
    /// reaches a curve (routing `pose_at` back to `STILL` leaves the clock
    /// advancing). This number changes only when a track does.
    pub fn tracked_position(&self, at: impl Into<Clock>) -> Option<[f64; 3]> {
        // The first track that moves a TRANSLATION, not simply the first track.
        // A `rotation` track leading the document answers `None` to a position
        // question while the document does carry a track — a page reading this
        // would see "a track that read nothing" rather than "a track that reads
        // something else". Measured on `scenes/cube-turn.toml`, whose only track
        // is a rotation: it made the browser lane fail before this filter.
        let first = self
            .tracks
            .iter()
            .find(|t| t.property == Property::Position && t.weight > 0.0)?;
        self.position_at(&first.target, at)
    }

    /// The blended value one property and axis hold at `seconds`, if any track
    /// moves it.
    fn blend(
        &self,
        node: &str,
        property: Property,
        axis: Axis,
        at: Clock,
        states: &BTreeMap<String, f32>,
    ) -> Option<f64> {
        // The blend is `midori_anim_core::blend`, not a second copy of it: that
        // function normalizes the weights before multiplying (a huge value and a
        // huge weight overflow to `inf` even though the answer is ordinary — the
        // core measured exactly that) and refuses a total that is zero, negative
        // or not finite. A mean spelled out here would have to remember all of
        // that, and the first cut did not: it answered `inf` and `NaN` for inputs
        // the core refuses.
        // A vector and a scalar on one node's property is a document the
        // NATIVE renderer refuses at mount ("one property is one answer, and
        // a scalar axis cannot share it with a whole-orientation track",
        // `midori-anim/src/lib.rs`). This reader blends them instead: it is
        // the more permissive answer, in the same direction as drawing a
        // still scene over one bad track — a browser that refused to draw
        // anything over it would be the worse outcome. The two disagree on
        // documents native never accepts, which is the side to err on.
        let mut contributions = Vec::new();
        for track in &self.tracks {
            if track.target != node || track.property != property {
                continue;
            }
            // A scalar track answers one axis; a vector track answers all three
            // from one key list and one weight. The `axis` test is what keeps a
            // scalar out of the other two axes — a vector has no axis of its own.
            let vector = track.vector.is_some();
            // A rotation track speaks for the whole orientation, not for one
            // Euler axis; without this it would answer the x axis from an
            // empty scalar key list.
            if track.rotation.is_some() {
                continue;
            }
            if !vector && track.axis != axis {
                continue;
            }
            // The share is the track's weight times its state's. The native
            // renderer skips a track that carries no weight (a zero weight
            // passes `check`) and one whose state is not playing; a negative or
            // NaN weight never gets that far because `check` refuses the
            // document at mount.
            let share = self.share_of(track, states);
            if share <= 0.0 {
                continue;
            }
            let t = clock_of(track.clock, &at);
            let value = match &track.vector {
                Some(vector) => {
                    let xyz = vector.value_at(t);
                    xyz[match axis {
                        Axis::X => 0,
                        Axis::Y => 1,
                        Axis::Z => 2,
                    }]
                }
                None => at_time_with(&track.keys, track.mode, track.interpolation, t),
            };
            contributions.push((value, share));
        }
        midori_anim_core::blend(&contributions)
    }
}

/// Which clock a track reads: elapsed seconds, or the frame being drawn.
fn clock_of(clock: TrackClock, at: &Clock) -> f64 {
    match clock {
        TrackClock::Scene => at.seconds,
        TrackClock::Frame => at.frame,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn doc(text: &str) -> SceneDocument {
        SceneDocument::from_text(text).unwrap()
    }

    // The repository's own sway scene: a cube moved along x by one
    // `anim.track`, keys at -1.5 -> 1.5 -> -1.5 over four seconds, looping.
    // Reading it is what the web renderer could not do before this slice — the
    // lookup answered `None` and every frame was the first key.
    #[test]
    fn the_repository_s_sway_scene_moves_its_cube_along_x() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "sway carries one anim.track");
        let start = tracks
            .position_at("left", 0.0)
            .expect("the track moves left");
        assert!((start[0] - -1.5).abs() < 1e-9, "at 0s: {start:?}");
        let middle = tracks.position_at("left", 2.0).expect("and at 2s");
        assert!((middle[0] - 1.5).abs() < 1e-9, "at 2s: {middle:?}");
    }

    // The clock has to reach the curve: the same track read at two times gives
    // two answers. A renderer that passed 0 for every frame would pass the
    // first assertion above and fail this one.
    #[test]
    fn the_clock_reaches_the_curve() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        let at = |t| tracks.position_at("left", t).map(|p| p[0]);
        let a = at(0.5).unwrap();
        let b = at(1.5).unwrap();
        assert!((a - b).abs() > 0.1, "0.5s {a} and 1.5s {b} must differ");
    }

    // `mode = "loop"` wraps: the third second is not past the end, it is the
    // curve again. Linear keys -1.5, 1.5, -1.5 over 4s read at 5s are the same
    // as at 1s.
    #[test]
    fn a_looping_track_wraps() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        let at = |t| tracks.position_at("left", t).map(|p| p[0]).unwrap();
        assert!((at(5.0) - at(1.0)).abs() < 1e-9, "5s wraps to 1s");
    }

    // A track that moves one axis must not zero the other two. `scene::frame`
    // writes each transform part from what `pose_at` answers, so a
    // `[x, 0, 0]` answer for a node placed at y = 1.4 drops it onto the ground —
    // measured while wiring this: the first cut answered `[x, 0, 0]` and the
    // cube fell to y = 0 the moment a track moved its x.
    #[test]
    fn a_track_that_moves_one_axis_keeps_the_other_two() {
        let text = concat!(
            "schema = 1\nid = \"axis\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "x = 0.0\ny = 1.4\nz = -3.0\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 2.5]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = tracks.position_at("box", 0.0).expect("the track moves x");
        assert!((at[0] - 2.5).abs() < 1e-9, "x comes from the track: {at:?}");
        // The transform is `f32` in the document and `f64` here, so the base is
        // the f32 spelling of 1.4 rather than the decimal: 1.399999976158142.
        assert!((at[1] - 1.4).abs() < 1e-6, "y stays: {at:?}");
        assert!((at[2] - -3.0).abs() < 1e-6, "z stays: {at:?}");
    }

    // The core's `blend` normalizes before multiplying because `value * weight`
    // overflows to `inf` when both are huge even though the answer is ordinary.
    // The first cut spelled out a mean here and answered `inf`, which went
    // straight into the model matrix. Two tracks at 8.9e307 say the mean is 4.
    #[test]
    fn huge_weights_do_not_overflow_the_blend() {
        let text = concat!(
            "schema = 1\nid = \"huge\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 3.0]]\nweight = 8.9e307\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\nweight = 8.9e307\n",
        );
        let tracks = Tracks::of(&doc(text));
        let x = tracks.position_at("box", 0.0).expect("both move it")[0];
        assert!(x.is_finite(), "the mean of 3 and 5 is finite: {x}");
        assert!((x - 4.0).abs() < 1e-6, "and it is 4, got {x}");
    }

    // `anim.rotation` is the quaternion kind: whole orientations, slerped. A
    // quarter turn about y over two seconds is a 45-degree turn at one second —
    // the number three.js gives for the same keys (`scenes/anim/turn.toml`'s
    // header), and not the Euler-axis answer of `cube-turn.toml`.
    // MUT:rotation-ignored — `orientation_at` answering `None` reddens this.
    #[test]
    fn a_rotation_track_slerps_a_quarter_turn() {
        let text = concat!(
            "schema = 1\nid = \"spin\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0], [2.0, 0.0, 0.7071068, 0.0, 0.7071068]]\n",
            "mode = \"loop\"\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 1, "one anim.rotation");
        let close = |a: Quaternion, b: Quaternion, what: &str| {
            for i in 0..4 {
                assert!((a[i] - b[i]).abs() < 1e-6, "{what}: {a:?} vs {b:?}");
            }
        };
        close(
            tracks
                .orientation_at("box", 0.0)
                .expect("the track turns it"),
            [0.0, 0.0, 0.0, 1.0],
            "identity at 0s",
        );
        close(
            tracks.orientation_at("box", 1.0).expect("and at 1s"),
            [0.0, 0.382_683, 0.0, 0.923_88],
            "45 degrees at 1s",
        );
        // The seam belongs to the cycle that just finished: at 2s the turn is
        // the full quarter, and half a second later the loop is a quarter of
        // the way through again — the same orientation as at 0.5s.
        close(
            tracks.orientation_at("box", 2.0).expect("and at the seam"),
            [
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            "90 degrees at the seam",
        );
        let again = tracks.orientation_at("box", 2.5).expect("and after it");
        let first = tracks.orientation_at("box", 0.5).expect("half way in");
        close(again, first, "2.5s wraps to 0.5s");
    }

    // The repository's own turn scene, read by the web renderer: one
    // `anim.rotation` turning the spinner, and no Euler answer beside it.
    // MUT:rotation-ignored — reddens this too.
    #[test]
    fn the_repository_s_turn_scene_turns_its_spinner() {
        let text = std::fs::read_to_string("../../scenes/anim/turn.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "turn carries one anim.rotation");
        let pose = tracks.pose_at("spinner", 1.0);
        let q = pose.orientation.expect("the orientation is the track's");
        assert!(
            (q[1] - 0.382_683).abs() < 1e-6 && (q[3] - 0.923_88).abs() < 1e-6,
            "{q:?}"
        );
        assert!(
            pose.rotate.is_none(),
            "no Euler axis track speaks: {pose:?}"
        );
    }

    // The crate's own spin scene: the quaternion kind on the web cube, so the
    // browser lane has a document to swap in. Read here because a scene must
    // never go unread.
    #[test]
    fn the_crate_s_own_spin_scene_spins_the_cube() {
        let text = std::fs::read_to_string("scenes/cube-spin.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "one anim.rotation");
        // A quarter turn about y over two seconds, from the identity: the
        // document's own numbers, pinned — 45 degrees at one second.
        let start = tracks
            .orientation_at("cube", 0.0)
            .expect("the track turns the cube");
        assert!(
            start[1].abs() < 1e-9 && (start[3] - 1.0).abs() < 1e-9,
            "identity at 0s: {start:?}"
        );
        let half = tracks.orientation_at("cube", 1.0).expect("and at 1s");
        assert!(
            (half[1] - 0.382_683).abs() < 1e-5,
            "45 degrees at 1s: {half:?}"
        );
        assert!(
            half[0].abs() < 1e-9 && half[2].abs() < 1e-9,
            "about y only: {half:?}"
        );
        let a = tracks
            .orientation_at("cube", 0.5)
            .expect("the track turns the cube");
        let b = tracks.orientation_at("cube", 1.5).expect("and later");
        assert!(
            (a[1] - b[1]).abs() > 0.3,
            "two samples differ: {a:?} vs {b:?}"
        );
        // And it is not a translation: the lane's `data-track` stays empty and
        // `data-tracks` says no translation track can answer.
        assert_eq!(tracks.translation_tracks(), 0);
        assert!(tracks.tracked_position(0.5).is_none());
    }

    // A document may write an unnormalised rotation (only all-zeros is
    // refused); the native plugin normalises each key once at mount because
    // slerp's thresholds assume unit length. Both keys here are twice their
    // unit length. Read a quarter of the way in, the slerp is 22.5 degrees
    // (y = sin 11.25 = 0.19509); on the unnormalised keys the dot product is
    // 2.83 and slerp takes its lerp branch, which answers 0.187 — a different
    // curve, measured. The final answer is unit length either way, so the
    // length alone proves nothing: the angle is the proof.
    // MUT:keys-not-normalised — skipping the normalise reddens this.
    #[test]
    fn unnormalised_keys_are_normalised_before_the_slerp() {
        let text = concat!(
            "schema = 1\nid = \"unit\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\n",
            "keys = [[0.0, 0.0, 0.0, 0.0, 2.0], [2.0, 0.0, 1.4142136, 0.0, 1.4142136]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let q = tracks
            .orientation_at("box", 0.5)
            .expect("the track turns it");
        assert!(
            (q[1] - 0.195_090_3).abs() < 1e-6,
            "22.5 degrees a quarter in: {q:?}"
        );
        assert!(
            q[0].abs() < 1e-9 && q[2].abs() < 1e-9,
            "about y only: {q:?}"
        );
        let length = q.iter().map(|p| p * p).sum::<f64>().sqrt();
        assert!((length - 1.0).abs() < 1e-9, "unit length: {length}");
    }

    // A rotation track answers for its target and for nothing else: the
    // target filter is the one thing that keeps a turn written for one node
    // from turning every node in the document. The mutation seat found no
    // document with a rotation track on one node and a question about another.
    // MUT:rotation-ignores-target — dropping the target test reddens this.
    #[test]
    fn a_rotation_track_answers_only_its_target() {
        let text = concat!(
            "schema = 1\nid = \"targets\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"other\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert!(
            tracks.orientation_at("box", 0.0).is_some(),
            "the target is turned"
        );
        assert!(
            tracks.orientation_at("other", 0.0).is_none(),
            "a node the track does not name is left alone"
        );
        assert!(tracks.pose_at("other", 0.0).orientation.is_none());
    }

    // Two rotation tracks on one node are slerped by weight, not averaged.
    //
    // Half a turn is where the two answers part company widely: identity at
    // weight 1 and a 180-degree turn at weight 2 is 120 degrees slerped
    // (y = sin 60 = 0.866), while a normalised mean of the components — the
    // thing a node's orientation must NOT be — gives 126.87 degrees
    // (y = 0.8944). The gap is 0.028, so the assertion below is a real one.
    // (A quarter turn is a poor witness: at these weights its mean is 60.72
    // degrees against slerp's 60, a 0.005 difference — measured, and the
    // comment used to claim 38 degrees for them.) Swapping the
    // weights gives 60 degrees, which is what proves the weight reaches the
    // slerp rather than being applied to the answer.
    // MUT:weights-swapped-in-blend — either half alone reddens this.
    #[test]
    fn two_rotation_tracks_slerp_by_weight() {
        let scene = |first: &str, second: &str| {
            format!(
                "schema = 1\nid = \"mix\"\n\n                 [[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n                 [[nodes]]\nid = \"a\"\nkind = \"anim.rotation\"\n[nodes.config]\n                 target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\nweight = {first}\n\n                 [[nodes]]\nid = \"b\"\nkind = \"anim.rotation\"\n[nodes.config]\n                 target = \"box\"\nkeys = [[0.0, 0.0, 1.0, 0.0, 0.0]]\nweight = {second}\n"
            )
        };
        let tracks = Tracks::of(&doc(&scene("1.0", "2.0")));
        let q = tracks.orientation_at("box", 0.0).expect("both turn it");
        assert!(
            (q[1] - 0.866_025).abs() < 1e-6,
            "120 degrees (sin 60 = 0.866): {q:?}"
        );
        let tracks = Tracks::of(&doc(&scene("2.0", "1.0")));
        let q = tracks.orientation_at("box", 0.0).expect("both turn it");
        assert!(
            (q[1] - 0.5).abs() < 1e-6,
            "60 degrees (sin 30 = 0.5): {q:?}"
        );
    }

    // A rotation track that carries no weight answers nothing (a zero weight
    // passes `check`), and one that does not parse is skipped rather than
    // failing the scene — the same two rules every other kind follows.
    #[test]
    fn a_rotation_track_with_no_weight_or_no_keys_is_skipped() {
        let scene = |config: &str| {
            format!(
                "schema = 1\nid = \"skip\"\n\n                 [[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n                 [[nodes]]\nid = \"t\"\nkind = \"anim.rotation\"\n[nodes.config]\n\
                 target = \"box\"\n{config}\n"
            )
        };
        let tracks = Tracks::of(&doc(&scene(
            "keys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\nweight = 0.0",
        )));
        assert_eq!(tracks.len(), 1, "a zero weight passes check");
        assert!(
            tracks.orientation_at("box", 0.0).is_none(),
            "and answers nothing"
        );
        let tracks = Tracks::of(&doc(&scene("keys = []")));
        assert_eq!(tracks.len(), 0, "no keys is refused by check");
        assert!(tracks.orientation_at("box", 0.0).is_none());
        let tracks = Tracks::of(&doc(&scene("keys = [[0.0, 0.0, 0.0, 0.0, 0.0]]")));
        assert_eq!(tracks.len(), 0, "an all-zeros rotation is refused by check");
    }

    // A rotation track speaks for the whole orientation and for no Euler axis:
    // a node with its own `rotate` and a quaternion track keeps that basis in
    // `rotate` (`None`: no axis track) and gets the track in `orientation`.
    // Without the skip in `blend`, the track would answer the x axis from an
    // empty scalar key list.
    // MUT:rotation-answers-euler-axis — removing the skip in `blend` reddens this.
    #[test]
    fn a_rotation_track_does_not_answer_a_euler_axis() {
        let text = concat!(
            "schema = 1\nid = \"basis\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "rotate = [0.6, 0.0, 0.4]\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let pose = tracks.pose_at("box", 0.0);
        assert!(
            pose.rotate.is_none(),
            "the Euler basis is the document's: {pose:?}"
        );
        assert!(
            pose.orientation.is_some(),
            "and the orientation is the track's"
        );
    }

    // The document chooses which clock a track reads. Two tracks on one node:
    // one on frames (0 to 6 over 60 frames), one on seconds (0 to 1 over one
    // second). A clock at 30 frames and one second answers 3 and 1; at 60
    // frames and no seconds, 6 and 0. Each track reads its own arrow.
    // MUT:frame-read-as-seconds — `clock_of` answering `at.seconds` for
    // `Frame` reddens the first assertion.
    #[test]
    fn a_frame_clocked_track_reads_the_frame_not_the_second() {
        let text = concat!(
            "schema = 1\nid = \"two-clocks\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nclock = \"frame\"\nkeys = [[0.0, 0.0], [60.0, 6.0]]\n\n",
            "[[nodes]]\nid = \"pulse\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"y\"\nkeys = [[0.0, 0.0], [1.0, 1.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = tracks
            .position_at(
                "box",
                Clock {
                    seconds: 1.0,
                    frame: 30.0,
                },
            )
            .unwrap();
        assert!((at[0] - 3.0).abs() < 1e-9, "frame 30 of 60: {at:?}");
        assert!((at[1] - 1.0).abs() < 1e-9, "second 1 of 1: {at:?}");
        let at = tracks
            .position_at(
                "box",
                Clock {
                    seconds: 0.0,
                    frame: 60.0,
                },
            )
            .unwrap();
        assert!((at[0] - 6.0).abs() < 1e-9, "frame 60 of 60: {at:?}");
        assert!((at[1] - 0.0).abs() < 1e-9, "second 0 of 1: {at:?}");
    }

    // A bare number is seconds on the reference rate, 60 frames a second — the
    // frame a still of that instant is drawn at (`SceneFrame::at_seconds`), and
    // the reading every test above has been taking. A document's own
    // `frame_rate` is the second argument.
    #[test]
    fn a_bare_seconds_value_is_the_reference_frame() {
        let text = concat!(
            "schema = 1\nid = \"still\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nclock = \"frame\"\nkeys = [[0.0, 0.0], [60.0, 6.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let x = |at: Clock| tracks.position_at("box", at).unwrap()[0];
        assert!(
            (x(1.0.into()) - 6.0).abs() < 1e-9,
            "one second is frame 60 at 60 fps"
        );
        assert!(
            (x(Clock::at_seconds(1.0, 30.0)) - 3.0).abs() < 1e-9,
            "and frame 30 at 30 fps"
        );
        assert_eq!(
            Clock::at_seconds(2.0, 60.0).frame,
            120.0,
            "the native still lane's number"
        );
    }

    // The crate's own frame scene: one loop a second at 60 frames a second,
    // keys written in frames. At half a second the frame is 30 and the cube is
    // at +2; at a quarter it is at 0; and a clock that says an eighth of a
    // second but frame 45 reads half way down the far slope (0) — the seconds
    // would have said -1.5, and frame 0 would have said -2: the frame moved it,
    // and only the frame. Read here because a scene must never go unread.
    // MUT:frame-read-as-seconds — the `late` assertions redden; so does a
    // `tracked_position` that ignores its clock.

    // A tilt is a document node; a glb's joint is not. One name, one owner: a
    // track whose target is a document node id moves that node, and a joint
    // that happens to share the name keeps the still pose — otherwise one
    // document would mean two things in the two renderers (native's anim
    // plugin can only address mounted nodes). A joint whose name no document
    // node claims does follow a track: a capability this renderer has today
    // and native does not, pinned rather than left to chance.
    //
    // MUT:joint-shares-the-document-namespace — dropping the `document_nodes`
    // guard reds the first assertion (the joint would take the node's pose).
    #[test]
    fn a_track_naming_a_document_node_leaves_a_joint_of_that_name_alone() {
        let text = concat!(
            "schema = 1\nid = \"joints\"\n\n",
            "[[nodes]]\nid = \"arm-a\"\nkind = \"mesh.cube\"\n[nodes.transform]\n",
            "x = 0.0\ny = 0.0\nz = 0.0\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-a\"\nproperty = \"position\"\naxis = \"x\"\nkeys = [[0.0, 0.0], [1.0, 4.0]]\n",
        );
        let doc = SceneDocument::from_text(text).expect("the probe document parses");
        let tracks = Tracks::of(&doc);
        assert_eq!(
            tracks.pose_at("arm-a", 1.0).position,
            Some([4.0, 0.0, 0.0]),
            "the document node takes its track"
        );
        assert!(
            tracks.pose_at_joint("arm-a", 1.0).position.is_none(),
            "a joint of the same name gets the still pose, not the node's track"
        );
        // A name no document node claims still answers, which is how a glb
        // joint can be animated at all.
        let text = concat!(
            "schema = 1\nid = \"joints\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-b\"\nproperty = \"position\"\naxis = \"x\"\nkeys = [[0.0, 0.0], [1.0, 4.0]]\n",
        );
        let doc = SceneDocument::from_text(text).expect("the probe document parses");
        let tracks = Tracks::of(&doc);
        assert_eq!(
            tracks.pose_at_joint("arm-b", 1.0).position,
            Some([4.0, 0.0, 0.0])
        );
    }

    #[test]
    fn the_crate_s_own_frame_scene_counts_frames() {
        let text = std::fs::read_to_string("scenes/cube-frame.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "one anim.track, on frames");
        let x = |at: Clock| tracks.position_at("cube", at).unwrap()[0];
        assert!((x(0.25.into()) - 0.0).abs() < 1e-9, "frame 15: half way up");
        assert!((x(0.5.into()) - 2.0).abs() < 1e-9, "frame 30: at +2");
        let late = Clock {
            seconds: 0.125,
            frame: 45.0,
        };
        assert!(
            (x(late) - 0.0).abs() < 1e-9,
            "frame 45: half way down: {}",
            x(late)
        );
        // Which is also what the page reads: the lane's `data-track`.
        let tracked = tracks.tracked_position(late).unwrap();
        assert!(
            (tracked[0] - 0.0).abs() < 1e-9,
            "tracked_position takes the clock: {tracked:?}"
        );
    }

    // The repository's own gait scene, read by the web renderer: two poses and
    // a machine that fades between them. Walk holds the cube at -1.5, run at
    // +1.5; the switch is at 2 s and takes 1 s, so 2.5 s is half way (0.0) —
    // the number in the scene's own header.
    // MUT:state-ignored — `share_of` answering the bare weight reddens this.
    #[test]
    fn the_repository_s_gait_scene_cross_fades_between_two_poses() {
        let text = std::fs::read_to_string("../../scenes/anim/gait.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 2, "walk and run, two anim.tracks");
        let x = |t: f64| tracks.position_at("walker", t).unwrap()[0];
        assert!((x(1.0) - -1.5).abs() < 1e-9, "walking at 1s: {}", x(1.0));
        assert!((x(2.5) - 0.0).abs() < 1e-9, "half way at 2.5s: {}", x(2.5));
        assert!((x(3.5) - 1.5).abs() < 1e-9, "running at 3.5s: {}", x(3.5));
        assert_eq!(tracks.state_at(1.0), Some("walk"));
        assert_eq!(tracks.state_at(3.0), Some("run"));
        let weights = tracks.weights_at(2.5);
        assert!(
            (f64::from(weights["walk"]) - 0.5).abs() < 1e-6,
            "{weights:?}"
        );
        assert!(
            (f64::from(weights["run"]) - 0.5).abs() < 1e-6,
            "{weights:?}"
        );
    }

    // The crate's own gait scene, on the web cube: the same machine, and the
    // two lane predicates — both tracks can move the translation, and at 2.5 s
    // the page's `data-track` reads half way. Read here because a scene must
    // never go unread.
    #[test]
    fn the_crate_s_own_gait_scene_fades_on_the_web_cube() {
        let text = std::fs::read_to_string("scenes/cube-gait.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.translation_tracks(), 2, "walk and run both move x");
        let at = tracks
            .tracked_position(2.5)
            .expect("a translation track answers");
        assert!((at[0] - 0.0).abs() < 1e-9, "half way: {at:?}");
        // Not at 2.5: the two weights tie there and the core's `max_by` answers
        // the alphabetically last of equals. Three quarters in, run leads.
        assert_eq!(
            tracks.state_at(2.75),
            Some("run"),
            "the state at full strength"
        );
    }

    // A track in a state that is not playing says nothing, and one with no
    // state plays whatever the machine is doing — the native system's rule.
    // A state the machine does not know is silent too (the native mount
    // refuses that document; at run time its lookup answers zero).
    // MUT:unknown-state-plays — `unwrap_or(0.0)` becoming `unwrap_or(1.0)`
    // reddens this.
    #[test]
    fn a_track_plays_only_in_its_state_and_unknowing_states_are_silent() {
        let text = concat!(
            "schema = 1\nid = \"states\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"anim.fsm\"\n[nodes.config]\nkeys = [[\"idle\", 0.0]]\nfade = 0.5\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 1.0]]\nstate = \"idle\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\nstate = \"gone\"\n\n",
            "[[nodes]]\nid = \"c\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"y\"\nkeys = [[0.0, 2.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = tracks.position_at("box", 0.0).expect("a and c speak");
        assert!(
            (at[0] - 1.0).abs() < 1e-9,
            "only idle's 1.0, not 5.0: {at:?}"
        );
        assert!(
            (at[1] - 2.0).abs() < 1e-9,
            "a track with no state plays: {at:?}"
        );
    }

    // Without a machine there is no state to be in: a track that names one is
    // silent, and the document's own transform stands — the native system's
    // `states.get(name).unwrap_or(0.0)` over an empty map. A machine that does
    // not parse or fails `check` is skipped the same way, and of two machines
    // the first is kept: a second one would make "which state are we in" a
    // question with two answers.
    // MUT:second-machine-wins — keeping the last reddens the snap assertion.
    #[test]
    fn no_machine_silences_stated_tracks_and_the_first_machine_is_kept() {
        let scene = |machine: &str| {
            format!(
                "schema = 1\nid = \"none\"\n\n\
                 [[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\nx = 9.0\n[nodes.config]\nasset = \"cube.glb\"\n\n\
                 {machine}\
                 [[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n\
                 target = \"box\"\naxis = \"x\"\nkeys = [[0.0, -1.5]]\nstate = \"walk\"\n\n\
                 [[nodes]]\nid = \"b\"\nkind = \"anim.track\"\n[nodes.config]\n\
                 target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 1.5]]\nstate = \"run\"\n"
            )
        };
        let tracks = Tracks::of(&doc(&scene("")));
        assert_eq!(
            tracks.len(),
            2,
            "the tracks parse; only the machine is missing"
        );
        assert!(
            tracks.position_at("box", 1.0).is_none(),
            "silent without a machine"
        );
        assert!(tracks.state_at(1.0).is_none());
        assert_eq!(tracks.weights_at(1.0).len(), 0);
        let broken = "[[nodes]]\nid = \"m\"\nkind = \"anim.fsm\"\n[nodes.config]\nfade = -1.0\nkeys = [[\"walk\", 0.0]]\n\n";
        assert!(
            Tracks::of(&doc(&scene(broken)))
                .position_at("box", 1.0)
                .is_none(),
            "a bad fade is refused by check"
        );
        // Two machines: the first snaps (fade 0), so at 2.5 s run is at full
        // strength and x is 1.5; the second (fade 1) would have said 0.0.
        let two = concat!(
            "[[nodes]]\nid = \"m1\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 0.0\n\n",
            "[[nodes]]\nid = \"m2\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
        );
        let tracks = Tracks::of(&doc(&scene(two)));
        let x = tracks.position_at("box", 2.5).unwrap()[0];
        assert!((x - 1.5).abs() < 1e-9, "the first machine snaps: {x}");
    }

    // The state weighs a rotation track too, through the same slerp-by-
    // accumulated-weight the core uses: identity in walk and a quarter turn in
    // run. A quarter into the fade (walk 0.75, run 0.25) the mix is a quarter
    // of the turn (22.5 degrees); half way it is 45 degrees.
    // MUT:state-ignored — the first assertion reddens (a bare weight is 45).
    #[test]
    fn a_rotation_track_fades_with_its_state() {
        let text = concat!(
            "schema = 1\nid = \"turn-gait\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\nstate = \"walk\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 0.0, 0.7071068, 0.0, 0.7071068]]\nstate = \"run\"\n",
        );
        let tracks = Tracks::of(&doc(text));
        let q = tracks.orientation_at("box", 2.25).expect("both speak");
        assert!(
            (q[1] - 0.195_090_3).abs() < 1e-6,
            "22.5 degrees a quarter in: {q:?}"
        );
        let q = tracks.orientation_at("box", 2.5).expect("both speak");
        assert!(
            (q[1] - 0.382_683_4).abs() < 1e-6,
            "45 degrees half way: {q:?}"
        );
    }

    // A track carrying no weight is skipped, the way the native renderer's
    // `if weight <= 0.0 { continue; }` skips it. The first cut let a negative
    // weight through and a NaN one poison the frame.
    #[test]
    fn a_track_with_no_weight_is_skipped() {
        let text = concat!(
            "schema = 1\nid = \"noweight\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\nx = 7.0\n[nodes.config]\n",
            "asset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 3.0]]\nweight = -1.0\n",
        );
        let tracks = Tracks::of(&doc(text));
        // `check` refuses a negative weight, so the track is dropped entirely and
        // the node has no track answer at all — `scene::frame` keeps its transform.
        assert_eq!(tracks.len(), 0, "a negative weight is not a valid track");
        assert_eq!(tracks.position_at("box", 0.0), None);
    }

    // `check` refuses a track whose keys are empty (and one whose keys are out
    // of order). Without it, `keys = []` read as the value 0 and dropped a node
    // sitting at x = 7 onto the origin — measured.
    #[test]
    fn a_track_with_no_keys_is_refused() {
        let text = concat!(
            "schema = 1\nid = \"nokeys\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\nx = 7.0\n[nodes.config]\n",
            "asset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = []\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 0, "empty keys are refused, not read as 0");
        assert_eq!(tracks.position_at("box", 0.0), None);
    }

    // A loop that actually distinguishes wrapping from holding the last key:
    // `sway.toml` above starts and ends at -1.5, so 5s and 1s agree whether the
    // clock wraps or stops (the mutation seat measured that the sway pin cannot
    // tell the two apart). Keys 0 -> 3 over one second: once past 1s a `once`
    // track holds 3, a `loop` track is back near 0.
    #[test]
    fn a_loop_that_is_not_a_palindrome_wraps() {
        let text = concat!(
            "schema = 1\nid = \"loop\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 0.0], [1.0, 3.0]]\nmode = \"loop\"\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = |t: f64| tracks.position_at("box", t).map(|p| p[0]).unwrap();
        assert!(
            (at(1.5) - 1.5).abs() < 1e-9,
            "1.5s is half way round again: {}",
            at(1.5)
        );
        assert!(
            (at(2.5) - 1.5).abs() < 1e-9,
            "and 2.5s is the same: {}",
            at(2.5)
        );
        assert!(
            at(1.5) < 3.0,
            "a loop does not hold the last key: {}",
            at(1.5)
        );
    }

    // The crate's own `scenes/cube-track.toml` is the document the browser
    // lane swaps in to see a track move. Nothing read it — `scenes_validate.py`
    // walks the repository root's `scenes/`, not this crate's, and no test
    // named it (the adversarial seat grepped: the file's own `id` line is its
    // only mention). Repository rule: a scene document must never go unread.
    #[test]
    fn the_crate_s_own_track_scene_parses_and_moves() {
        let text = std::fs::read_to_string("scenes/cube-track.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "one anim.track, moving the cube");
        let at = |t: f64| tracks.position_at("cube", t).map(|p| p[0]).unwrap();
        // keys [[0,-2],[1,2],[2,-2]]: half a second in, x is on its way up.
        assert!((at(0.0) - -2.0).abs() < 1e-9, "starts at -2: {}", at(0.0));
        assert!(
            (at(0.5) - 0.0).abs() < 1e-9,
            "half way to +2 at 0.5s: {}",
            at(0.5)
        );
        assert!((at(1.0) - 2.0).abs() < 1e-9, "+2 at 1s: {}", at(1.0));
        // Which is what the probe reads as `data-track` on two samples.
        assert!(tracks.tracked_position(0.0) != tracks.tracked_position(0.5));
    }

    // The repository's own hop scene: a cube moved along two axes at once by one
    // `anim.vector`, whose three keys are not points on one line (the middle one
    // is up in the air). Before this slice only `anim.track` was read, so a
    // vector scene was the still first key.
    #[test]
    fn the_repository_s_hop_scene_moves_on_two_axes() {
        let text = std::fs::read_to_string("../../scenes/anim/hop.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "hop carries one anim.vector");
        // keys [[0,-1.5,-1,0],[2,0,1.5,0],[4,1.5,-1,0]]: the middle one is up in
        // the air, which is the point of the scene — a line through three
        // collinear keys stays a line however the curve is read, and a hop needs
        // a key that is not on it. Assert the hop itself, not merely "something
        // moved": y is -1 on the ground and 1.5 at the top.
        let start = tracks
            .position_at("glider", 0.0)
            .expect("the vector moves it");
        let top = tracks.position_at("glider", 2.0).expect("and at 2s");
        assert!(
            (start[1] - -1.0).abs() < 1e-9,
            "on the ground at 0s: {start:?}"
        );
        assert!((top[1] - 1.5).abs() < 1e-9, "in the air at 2s: {top:?}");
        assert!(top[1] > start[1], "the hop goes up: {start:?} -> {top:?}");
        // And the x moved too — one key list, three axes.
        assert!(
            (start[0] - top[0]).abs() > 0.1,
            "x moves as well: {start:?} -> {top:?}"
        );
    }

    // A vector carries ONE weight for its three axes: another track on x cannot
    // take a different share than the vector gives x, which is the whole point
    // of the kind (`midori-anim-core`'s docs: two scalar tracks can move three
    // axes too — what they cannot do is make the axes take one share).
    #[test]
    fn a_vector_answers_every_axis_from_its_one_key_list() {
        let text = concat!(
            "schema = 1\nid = \"vec\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"v\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 1.0, 2.0, 3.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at = tracks
            .position_at("box", 0.0)
            .expect("the vector moves all three");
        assert!((at[0] - 1.0).abs() < 1e-9, "x from the vector: {at:?}");
        assert!((at[1] - 2.0).abs() < 1e-9, "y from the vector: {at:?}");
        assert!((at[2] - 3.0).abs() < 1e-9, "z from the vector: {at:?}");
    }

    // The kind's whole reason: a vector's three axes take ONE share, and a
    // track's weight is that share. With one vector in the document every
    // weight normalizes to the same answer, so the test above cannot see it —
    // this one puts a second track on x with a DIFFERENT weight, and the
    // weighted mean on x is what changes if the vector's weight is dropped.
    //
    // Note what it does NOT show: y and z are the vector's own values, not
    // scaled ones. `blend` is per axis and on an axis with one contributor the
    // share cancels out. The first cut of this test asserted the scaled numbers
    // and failed, which is how that got noticed.
    #[test]
    fn a_vector_weight_reaches_the_blend() {
        let both = concat!(
            "schema = 1\nid = \"share\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"v\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = [[0.0, 2.0, 4.0, 6.0]]\nweight = 2.0\n\n",
            "[[nodes]]\nid = \"s\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\nweight = 1.0\n",
        );
        let tracks = Tracks::of(&doc(both));
        assert_eq!(tracks.len(), 2, "a vector and a scalar on one node");
        let at = tracks.position_at("box", 0.0).expect("both move it");
        // The vector carries weight 2.0 and the scalar 1.0 — asymmetric on
        // purpose: with both at 1.0, replacing the vector's weight with 1.0 is
        // invisible (the seam seat measured that the first cut could not see
        // it). x is the weighted mean of the vector's 2.0 and the scalar's
        // 0.0 = (2*2 + 1*0)/3 = 4/3. y and z are the vector's own values — see
        // the note above.
        assert!(
            (at[0] - 4.0 / 3.0).abs() < 1e-9,
            "x is the weighted mean (2*2 + 1*0)/3: {at:?}"
        );
        // y and z have no second contributor, so the vector's own values are
        // the whole answer there — the blend is per axis, and on an axis with
        // one track the share cancels out. That asymmetry is what the vector
        // kind is for: its three axes always move by the same share OF THE MIX,
        // and on y that share is everything.
        assert!(
            (at[1] - 4.0).abs() < 1e-9,
            "y is the vector's own 4.0: {at:?}"
        );
        assert!(
            (at[2] - 6.0).abs() < 1e-9,
            "z is the vector's own 6.0: {at:?}"
        );
    }
    // `check` refuses a vector whose keys are empty, the same way it refuses a
    // scalar track's: a vector with no keys read as 0 would drop the node to the
    // origin (the scalar failure this file already pins).
    #[test]
    fn a_vector_with_no_keys_is_refused() {
        let text = concat!(
            "schema = 1\nid = \"novec\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\nx = 7.0\n[nodes.config]\n",
            "asset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"v\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"box\"\nkeys = []\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 0, "an empty vector is refused, not read as 0");
        assert_eq!(tracks.position_at("box", 0.0), None);
    }

    // A rotation track writes an axis of the node's Euler rotation; a scale
    // track writes an axis of its size. Neither was read before this slice:
    // `position_at` only ever asked for `Property::Position`, so a scene that
    // turned or grew its model drew it still.
    #[test]
    fn a_rotation_track_turns_the_node() {
        let text = concat!(
            "schema = 1\nid = \"turn\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"rotation\"\naxis = \"y\"\n",
            "keys = [[0.0, 0.0], [2.0, 3.14159265358979]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at0 = tracks.pose_at("box", 0.0);
        assert!(at0.rotate.is_some(), "the rotation track speaks: {at0:?}");
        assert!(at0.rotate.unwrap()[1].abs() < 1e-9, "0 at 0s: {at0:?}");
        let at2 = tracks.pose_at("box", 2.0);
        let y = at2.rotate.expect("still a rotation")[1];
        assert!((y - std::f64::consts::PI).abs() < 1e-6, "pi at 2s: {y}");
        // And the position is untouched: no track moves it.
        assert!(at0.position.is_none(), "no position track: {at0:?}");
    }

    #[test]
    fn a_scale_track_grows_the_node() {
        let text = concat!(
            "schema = 1\nid = \"grow\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"s\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 1.0], [2.0, 3.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let at0 = tracks.pose_at("box", 0.0);
        assert!(
            (at0.scale.expect("a scale")[0] - 1.0).abs() < 1e-9,
            "1 at 0s: {at0:?}"
        );
        let at2 = tracks.pose_at("box", 2.0);
        assert!(
            (at2.scale.expect("a scale")[0] - 3.0).abs() < 1e-9,
            "3 at 2s: {at2:?}"
        );
    }

    // A part no track moves keeps the document's own value: the rotation track
    // above must not zero the scale the document wrote, and vice versa.
    #[test]
    fn a_track_leaves_the_parts_it_does_not_move_alone() {
        let text = concat!(
            "schema = 1\nid = \"parts\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.transform]\n",
            "scale = [2.0, 2.0, 2.0]\nrotate = [0.0, 0.5, 0.0]\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"t\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"rotation\"\naxis = \"y\"\nkeys = [[0.0, 1.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let pose = tracks.pose_at("box", 0.0);
        assert!((pose.rotate.expect("the track turns it")[1] - 1.0).abs() < 1e-9);
        assert!(
            pose.scale.is_none(),
            "no scale track: the document's 2.0 stands"
        );
        assert!(pose.position.is_none(), "and no position track either");
    }

    // The crate's own `scenes/cube-turn.toml`, the document the browser lane
    // swaps in to see a rotation track reach the picture. Read it here so it
    // cannot rot: the spin is about y from 0 to a quarter turn over two
    // seconds, and the document also gives the cube a still rotation about x
    // so the turn is visible on a symmetric cube.
    #[test]
    fn the_crate_s_own_turn_scene_turns_the_cube() {
        let text = std::fs::read_to_string("scenes/cube-turn.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.len(), 1, "one anim.track, turning the cube");
        let at = |t: f64| tracks.pose_at("cube", t);
        let start = at(0.0);
        let middle = at(1.0);
        assert!(
            (start.rotate.expect("the track speaks")[1] - 0.0).abs() < 1e-9,
            "0 at 0s: {start:?}"
        );
        let y = middle.rotate.expect("and at 1s")[1];
        // Half of the document's own end value (the scene writes 1.5708, not
        // pi/2, so its half is 0.7854): read it from the scene rather than
        // writing the number a second time.
        let end = tracks
            .pose_at("cube", 2.0)
            .rotate
            .expect("the track answers at 2s")[1];
        assert!(
            (y - end / 2.0).abs() < 1e-9,
            "half of the end value: {y} vs {end}"
        );
        // `pose.rotate` is the node's WHOLE Euler rotation: the track's answer
        // for y, the document's still value (0.6 about x, 0.4 about z) for the
        // axes no track moves. That is what `scene` composes, so the document's
        // tilt survives the spin.
        let whole = start.rotate.expect("speaks");
        assert!(
            (whole[0] - 0.6).abs() < 1e-6,
            "x keeps the document's 0.6: {whole:?}"
        );
        assert!(
            (whole[2] - 0.4).abs() < 1e-6,
            "z keeps the document's 0.4: {whole:?}"
        );
    }

    // A node with no `[nodes.transform]` stands at unit scale. The first cut
    // derived `Default` for `Base`, which makes scale `[0.0; 3]`: a node with
    // only an x scale track answered `Some([v, 0, 0])` and the model collapsed
    // to a plane — the adversarial and the mutation seats each measured it.
    #[test]
    fn a_node_with_no_transform_keeps_unit_scale() {
        let text = concat!(
            "schema = 1\nid = \"nobase\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"s\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 2.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        let pose = tracks.pose_at("box", 0.0);
        let scale = pose.scale.expect("the track moves x");
        assert!((scale[0] - 2.0).abs() < 1e-9, "x is the track's: {scale:?}");
        assert!(
            (scale[1] - 1.0).abs() < 1e-9,
            "y is unit, not zero: {scale:?}"
        );
        assert!(
            (scale[2] - 1.0).abs() < 1e-9,
            "z is unit, not zero: {scale:?}"
        );
    }

    // The two predicates the browser lane reads: how many tracks can answer a
    // translation, and which node's translation they answer. Both were additions
    // of the W3d delta with no unit test — the adversarial seat mutated each one
    // back and got 45 green.
    #[test]
    fn the_translation_predicates_count_and_pick_position_tracks_only() {
        // One rotation track first, then one translation track: the count is 1
        // (not 2) and the position lookup finds the second node, not the first.
        let text = concat!(
            "schema = 1\nid = \"preds\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"a\"\nproperty = \"rotation\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"slide\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"b\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 2, "both tracks are in the document");
        assert_eq!(
            tracks.translation_tracks(),
            1,
            "only one moves a translation"
        );
        let p = tracks.tracked_position(0.0).expect("the slide answers");
        assert!(
            (p[0] - 5.0).abs() < 1e-9,
            "and it is node b's 5.0, not a's: {p:?}"
        );
    }

    // A `weight = 0.0` translation track passes `check` and answers nothing, so
    // it must not be counted: counting it made the browser lane expect a
    // position the blend could not give (the adversarial seat measured that).
    #[test]
    fn a_zero_weight_translation_track_is_not_counted() {
        let text = concat!(
            "schema = 1\nid = \"zerow\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"z\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\nweight = 0.0\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 1, "the track parses: check allows weight 0");
        assert_eq!(tracks.translation_tracks(), 0, "but it cannot answer");
        assert_eq!(tracks.tracked_position(0.0), None);
    }

    // The count and the lookup agree on which tracks can answer: a zero-weight
    // translation track on one node, leading a real one on another. Before the
    // filter reached `tracked_position` too, the count said 1 and the lookup
    // found the zero-weight track first and answered nothing — `data-tracks: 1`
    // with an empty `data-track`, the false failure this pair exists to avoid
    // (the adversarial seat measured it).
    #[test]
    fn a_zero_weight_track_leading_another_node_is_skipped_by_the_lookup() {
        let text = concat!(
            "schema = 1\nid = \"lead\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"dead\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"a\"\naxis = \"x\"\nkeys = [[0.0, 1.0]]\nweight = 0.0\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"live\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"b\"\naxis = \"x\"\nkeys = [[0.0, 5.0]]\nweight = 1.0\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 2);
        assert_eq!(
            tracks.translation_tracks(),
            1,
            "the dead one is not counted"
        );
        let found = tracks.tracked_position(0.0).expect("the live one is found");
        assert!(
            (found[0] - 5.0).abs() < 1e-9,
            "and it is b's 5.0: {found:?}"
        );
    }

    // A node no track names is still where the document put it.
    #[test]
    fn an_untracked_node_has_no_track_answer() {
        let text = std::fs::read_to_string("../../scenes/anim/sway.toml").unwrap();
        let tracks = Tracks::of(&doc(&text));
        assert_eq!(tracks.position_at("nobody", 1.0), None);
    }

    // Two tracks on one axis blend by weight, which is what the native renderer
    // does. Half at -1.5 and half at 1.5 is 0, not whichever came first.
    #[test]
    fn two_tracks_on_one_axis_blend_by_weight() {
        let text = concat!(
            "schema = 1\nid = \"blend\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            // Asymmetric values on purpose: -1.5 and 1.5 average to 0, which a
            // weighted sum without dividing ALSO produces (-1.5 + 1.5 = 0) — the
            // mutation seat measured that this pin could not tell a mean from a
            // sum. -3.0 and 0.5 average to -1.25, and the sum is -2.5.
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, -3.0]]\nweight = 1.0\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"box\"\naxis = \"x\"\nkeys = [[0.0, 0.5]]\nweight = 1.0\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 2);
        let x = tracks.position_at("box", 0.0).expect("both move it")[0];
        assert!(
            (x - -1.25).abs() < 1e-9,
            "the blend of -3.0 and 0.5 is -1.25, got {x}"
        );
    }

    // A track whose config does not parse is skipped, not fatal: a browser that
    // refused to draw anything over one bad track would be a worse answer than
    // drawing the still scene.
    #[test]
    fn a_broken_track_is_skipped() {
        let text = concat!(
            "schema = 1\nid = \"bad\"\n\n",
            "[[nodes]]\nid = \"box\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"cube.glb\"\n\n",
            "[[nodes]]\nid = \"broken\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "keys = \"not a list of pairs\"\n",
        );
        let tracks = Tracks::of(&doc(text));
        assert_eq!(tracks.len(), 0, "the broken one is dropped");
    }
}
