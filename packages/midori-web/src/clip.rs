//! The glb's own animation clips, and the one a document plays.
//!
//! The native renderer's `model.gltf` reads `animation = "<clip>"` and plays
//! the clip of that name out of the file (three.js's `mixer.clipAction(name)`,
//! `packages/midori-model/src/lib.rs`'s `ModelConfig::animation`); `gltf` reads
//! what an `animations[]` entry says, and this module is the join the way
//! `skin` is the join for the node tree — it resolves the document's request
//! to one parsed [`Clip`] and samples it at the scene clock into the pose
//! lookup `skin::joint_matrices` takes.
//!
//! ```text
//! channel(target = "arm-b", path = translation) at seconds
//!   -> value: the key before/after it, lerped (STEP holds the key before)
//!   -> Pose { position: .. }  keyed by the glb node NAME
//!   -> joint_pose(played, joint, tracks, clock): the clip's parts win, the
//!      rest is `Tracks::pose_at_joint` (STILL for a joint no track names)
//!   -> skin::palette
//! ```
//!
//! # What the document says
//!
//! `animation` names a clip of the file; left out, nothing plays. A name the
//! file does not carry plays **nothing**, silently: native's
//! `play_model_animations` looks the name up in the loaded glTF's
//! `named_animations` and, when it finds none, re-issues the load request and
//! `continue`s (`packages/midori-model/src/lib.rs:2959-2974`) — a file that
//! never lands is a model that never moves, and no still says otherwise. This
//! reader draws the bind pose in the same case, for the same reason.
//!
//! `animation_weight` is 0..=1 and defaults to 1 (native's `full_weight`). One
//! clip is the whole mixer: a weight of 0.5 plays the clip whole, exactly what
//! three.js's single-action mixer does and what native's one-node graph does
//! (`seek_clip`'s own doc). A weight of 0 holds the pose — native's
//! `setEffectiveWeight(0)` and bevy's `weight == 0.0` skip the clip
//! (`bevy_animation-0.20.1/src/lib.rs:1226-1234`), so every node keeps the
//! file's own transform: the bind pose. This module reads that as "do not
//! sample", and leaves `Pose::STILL` everywhere the clip would have spoken.
//! A weight outside 0..=1 is refused by name, as native's `look_issue` refuses
//! it, and so is a weight written beside no `animation` ("weighs an
//! `animation` clip and nothing else"). `time_scale` is **not** read: native
//! refuses it on anything but a holographic surface (`look_issue`), and the
//! web component draws no holographic surface, so the key is another slice.
//!
//! # Which time, and whether it loops
//!
//! The clock is `Clock.seconds` — the scene clock, so a browser still would
//! pin the clip's first second the way native's `--at N` does.
//!
//! The clip does **not** loop, and the choice is native's, checked in bevy's
//! own source rather than assumed: bevy's `RepeatAnimation` defaults to
//! `Never` (`bevy_animation-0.20.1/src/lib.rs:484-491`), and native never lets
//! the repeat rule run anyway — `seek_clip` pauses every clip and seeks it to
//! the scene clock every frame (`packages/midori-model/src/lib.rs:2917-2923,
//! 3003-3011`), so bevy's `advance` never
//! touches the seek time. What samples the key is then
//! `Curve::sample_clamped` (`bevy_animation-0.20.1/src/animation_curves.rs:381`,
//! `gltf_curves.rs`'s `LeftTail`/`RightTail` arms answering the first and last
//! values), so a clock past the last key holds the last key, and one before
//! the first key holds the first. [`sample`](Playback::sample) clamps the same
//! way, with the vocabulary `anim.track`'s [`Mode::Once`] has
//! (`midori-anim-core`). A looping clip would be a new key on the document.
//!
//! # The skinning seam
//!
//! A clip targets **glb node names** — bevy_gltf mounts the animation root and
//! addresses its targets by node name, and `gltf::Channel::target` is exactly
//! that name (`#<index>` for a node the file does not name). A joint is posed
//! by the name `skin::joint_matrices` asks it by, so the two meet without a
//! translation layer.
//!
//! [`joint_pose`] is the priority the two players keep: **every part the clip
//! speaks for replaces the track's answer** (a clip is the file's own
//! animation, and playing it is asking for it), part by part — a clip that
//! moves a joint's translation leaves its rotation to the track. A part no
//! channel covers, and a joint no channel targets, keep
//! [`Tracks::pose_at_joint`]'s answer, which is [`Pose::STILL`] for every
//! joint a document's tracks do not name — and a still pose leaves the joint
//! where the file's node tree binds it. A clip's address space is the glb, not
//! the document, so the name-namespace rule `pose_at_joint` keeps (a track
//! naming a document node leaves a same-named joint alone) does not silence a
//! clip: the clip drives the joint it names either way.
//!
//! # CUBICSPLINE
//!
//! A CUBICSPLINE sampler stores three values a key — the in-tangent, the value
//! and the out-tangent (glTF 2.0 Appendix C) — and `gltf` keeps them as three
//! output rows a key. Between keys `k` and `k+1`, with `td = t[k+1] - t[k]`
//! and `s = (t - t[k]) / td`, the specification's polynomial is
//!
//! ```text
//! p(t) = (2s³ - 3s² + 1) v_k + (s³ - 2s² + s) td b_k
//!      + (-2s³ + 3s²) v_{k+1} + (s³ - s²) td a_{k+1}
//! ```
//!
//! where `a` is the in-tangent and `b` the out-tangent (Khronos glTF 2.0,
//! Appendix C "Interpolation", CUBICSPLINE). Every component is interpolated
//! by that one polynomial — a rotation included, and its quaternion is then
//! normalized: glTF 2.0 says a rotation's quaternion is renormalized after
//! interpolating its components, and bevy does exactly that
//! (`CubicRotationCurve::sample_clamped`,
//! `bevy_animation-0.20.1/src/gltf_curves.rs:125-137`, calling
//! `cubic_spline_interpolation` at `:371-388`, whose arguments are the
//! value, the out-tangent, the in-tangent, the next value and the span).
//! It is NOT a slerp of the two keys, and the tangents are not slerped either.
//! A clip with one key has no span to read: its value row (the middle of the
//! three) stands.
//!
//! # The weights path
//!
//! `target.path = "weights"` carries the whole array of morph-target weights
//! at a key — one block of `n` numbers, `n` the mesh's target count — so a
//! sample is one whole array and not one scalar: [`Playback::weights`] answers
//! the played clip's own weights at the clock, and [`weights_of`] says how
//! that array meets the document's `anim.morph` tracks — **the clip wins over
//! the whole array**, the way a clip's pose wins over a track on a joint. That
//! is the native renderer's order too: its `anim.morph` system runs in
//! `Update` (`packages/midori-anim/src/lib.rs:537,600`) and writes
//! `MorphWeights`, and bevy's `animate_targets` runs in `PostUpdate`
//! (`bevy_animation-0.20.1/src/lib.rs:1322-1339`), where
//! `WeightsCurveEvaluator::commit` overwrites `MorphWeights` entries from the
//! clip's sample (`morph.rs:202-225`) — so the clip's weights replace the
//! tracks' whole array, not one slot of it.
//!
//! # A clip that moves the model, not only the skin
//!
//! A channel may target any node of the glb, not only a joint. For an
//! unskinned mesh, the node drawing the mesh has a world transform in the
//! file's node tree, and the clip moves it; [`model_matrix`] composes that
//! world transform (each node's local overlaid with the clip's pose for its
//! name) and `scene::frame` multiplies it after the document's own
//! `[nodes.transform]` pose, so the draw's `u_model` is `document × glb`. For a
//! **skinned** mesh [`model_matrix`] is the identity: glTF ignores the
//! transform of the node that carries a skinned mesh, and bevy's vertex stage
//! does the same (`bevy_pbr-0.20.1/src/render/mesh.wesl:45-54` takes
//! `skin_model` instead of the mesh entity's `world_from_local`), so every
//! motion in the node tree reaches the picture through the joint palette,
//! which composes the same clip poses over the whole tree.
//!
//! The boundary: a channel targeting a node that is not an ancestor of the
//! mesh node moves nothing in an unskinned draw's model matrix (one mesh, one
//! draw) — in a skinned draw it still reaches the palette if a joint hangs
//! under it, because the palette composes the whole tree. A node the clip does
//! not speak for keeps the file's own transform. A document track still
//! addresses a joint only; a non-joint glb node follows the clip alone, never
//! a document track.
//!
//! # Cost
//!
//! One sample a channel a frame: the palette is recomputed each draw anyway,
//! and a channel is a binary search and one interpolation (a rotation's two
//! LINEAR keys are slerped; a CUBICSPLINE key is one polynomial a component).
//! The unskinned model matrix walks the file's node tree once a draw.

#![forbid(unsafe_code)]

use crate::gltf::{Channel, ChannelPath, Clip, Interpolation, Node, Skin};
use crate::math::Mat4;
use crate::tracks::{Clock, Pose, Tracks};
use midori_anim_core::{normalise, slerp};
use midori_scene::SceneDocument;

use std::collections::{BTreeMap, BTreeSet};

/// The clip a document asked to play, resolved against the glb it draws.
///
/// Built once at boot ([`Playback::of`]) and sampled every frame. [`None`] for
/// the clip when the document names no animation, names one the file does not
/// carry (native plays nothing then — the module docs say where), or names one
/// at a weight of zero.
#[derive(Debug, Clone)]
pub struct Playback {
    clip: Option<Clip>,
    weight: f64,
}

impl Playback {
    /// Resolve the document's `model.gltf` `animation` / `animation_weight`
    /// against the clips the glb carries.
    ///
    /// `Err` for a configuration native refuses at mount, by the same name: a
    /// weight that is not a finite number in 0..=1, a weight written beside no
    /// `animation`, an `animation` that is not a string, and — this component's
    /// own limit, the way `asset::glb_url_of` refuses two glb files — two
    /// `model.gltf` nodes asking for different clips: one palette is shared by
    /// every draw, so one playback is what the picture can carry.
    ///
    /// A clip name the file does not carry is **not** an error: it plays
    /// nothing, as native's `play_model_animations` does.
    ///
    /// MUT:clip-weight-range-unchecked — dropping the range test reds
    /// `an_animation_weight_outside_the_share_is_refused_by_name`;
    /// MUT:clip-weight-without-animation-accepted — dropping the pair test reds
    /// the same test; MUT:clip-two-models-crossed — choosing the last model's
    /// clip reds `two_models_asking_for_different_clips_are_refused`.
    pub fn of(document: &SceneDocument, animations: &[Clip]) -> Result<Playback, String> {
        let mut chosen: Option<(Option<String>, f64)> = None;
        for node in document.walk() {
            if node.kind != "model.gltf" {
                continue;
            }
            let animation = match node.config.get("animation") {
                None => None,
                Some(value) => match value.as_str() {
                    Some(name) => Some(name.to_owned()),
                    None => {
                        return Err(format!(
                            "model.gltf `{}`'s `animation` is not a string",
                            node.id
                        ));
                    }
                },
            };
            let weight = match node.config.get("animation_weight") {
                None => 1.0,
                Some(value) => match value.as_float() {
                    Some(weight) => weight,
                    None => match value.as_integer() {
                        Some(integer) => integer as f64,
                        None => {
                            return Err(format!(
                                "model.gltf `{}`'s `animation_weight` is not a number",
                                node.id
                            ));
                        }
                    },
                },
            };
            if !(weight.is_finite() && (0.0..=1.0).contains(&weight)) {
                return Err(format!(
                    "model.gltf `{}`: `animation_weight` is a share of the mix, from 0 to 1",
                    node.id
                ));
            }
            if animation.is_none() && weight != 1.0 {
                return Err(format!(
                    "model.gltf `{}`: `animation_weight` weighs an `animation` clip and nothing else",
                    node.id
                ));
            }
            if let Some((first_animation, first_weight)) = &chosen {
                if first_animation != &animation || *first_weight != weight {
                    return Err(format!(
                        "two model.gltf nodes ask for different animations or weights ({:?} at weight {} and {:?} at weight {}), and this component plays one clip over one shared palette",
                        first_animation.as_deref(),
                        first_weight,
                        animation.as_deref(),
                        weight,
                    ));
                }
                continue;
            }
            chosen = Some((animation, weight));
        }
        let (animation, weight) = chosen.unwrap_or((None, 1.0));
        let clip = animation.as_deref().and_then(|name| {
            animations
                .iter()
                .find(|clip| clip.name.as_deref() == Some(name))
                .cloned()
        });
        Ok(Playback { clip, weight })
    }

    /// The clip being played, when one is — `data-clip` on the canvas. `None`
    /// for a document that names nothing, a name the file does not carry, or a
    /// weight of zero.
    pub fn clip_name(&self) -> Option<&str> {
        if self.weight <= 0.0 {
            return None;
        }
        self.clip.as_ref()?.name.as_deref()
    }

    /// Whether a clip will be sampled at all: one resolved **and** weighed
    /// above zero.
    pub fn is_playing(&self) -> bool {
        self.clip.is_some() && self.weight > 0.0
    }

    /// Every node the played clip speaks for at `seconds`, keyed by the glb
    /// node's name, with one [`Pose`] a node holding whichever transform parts
    /// its channels cover. A `weights` channel is not a transform part: it is
    /// [`Playback::weights`]'s answer and never a key here.
    ///
    /// Empty when nothing plays — no clip, an unknown name, or a weight of
    /// zero, which holds the bind pose by not sampling at all. `seconds` is
    /// clamped to the clip's own key range: before the first key the first key
    /// stands, past the last key the last one.
    ///
    /// MUT:clip-samples-at-zero — sampling at 0 whatever the clock reds
    /// `the_repository_s_clip_scene_plays_its_named_clip`;
    /// MUT:clip-weight-zero-plays — dropping the weight guard reds
    /// `a_weight_of_zero_holds_the_bind_pose_and_half_plays_whole`.
    pub fn sample(&self, seconds: f64) -> BTreeMap<String, Pose> {
        let Some(clip) = &self.clip else {
            return BTreeMap::new();
        };
        if self.weight <= 0.0 {
            return BTreeMap::new();
        }
        let mut poses: BTreeMap<String, Pose> = BTreeMap::new();
        for channel in &clip.channels {
            if channel.path == ChannelPath::Weights {
                continue;
            }
            let value = sample_channel(channel, seconds);
            let pose = poses.entry(channel.target.clone()).or_insert(Pose::STILL);
            match channel.path {
                ChannelPath::Translation => {
                    pose.position = Some([
                        f64::from(value[0]),
                        f64::from(value[1]),
                        f64::from(value[2]),
                    ]);
                }
                ChannelPath::Rotation => {
                    // Normalised here rather than trusted: a slerp's
                    // thresholds and `Mat4::trs` both assume unit length, a
                    // CUBICSPLINE renormalizes where glTF says to, and glTF's
                    // own rule for the values is a SHOULD.
                    pose.orientation = Some(normalise([
                        f64::from(value[0]),
                        f64::from(value[1]),
                        f64::from(value[2]),
                        f64::from(value[3]),
                    ]));
                }
                ChannelPath::Scale => {
                    pose.scale = Some([
                        f64::from(value[0]),
                        f64::from(value[1]),
                        f64::from(value[2]),
                    ]);
                }
                ChannelPath::Weights => {}
            }
        }
        poses
    }

    /// The morph-target weights the played clip's `weights` channel answers at
    /// `seconds`, one number per morph target of the mesh in the glb's slot
    /// order. `None` when nothing plays or the clip carries no weights
    /// channel — the caller then keeps the document's `anim.morph` answer
    /// ([`weights_of`]).
    ///
    /// A weight of zero holds the bind pose here too: nothing plays, so no
    /// array is answered, exactly like the transform parts.
    ///
    /// MUT:clip-weights-ignored — answering `None` always reds
    /// `the_repository_s_grow_clip_reads_its_whole_weight_array`.
    pub fn weights(&self, seconds: f64) -> Option<Vec<f32>> {
        let clip = self.clip.as_ref()?;
        if self.weight <= 0.0 {
            return None;
        }
        clip.channels
            .iter()
            .find(|channel| channel.path == ChannelPath::Weights)
            .map(|channel| sample_channel(channel, seconds))
    }
}

/// The pose a joint takes at `clock`: each part the played clip speaks for
/// replaces the part [`Tracks::pose_at_joint`] answers, and a part no channel
/// covers keeps the track's answer — [`Pose::STILL`] for every joint a
/// document's tracks do not name, which leaves the joint where the file's node
/// tree binds it.
///
/// The clip wins where both speak: playing a clip is asking for it. A clip's
/// target space is the glb, not the document, so a document node that happens
/// to share a joint's name does not silence the clip (the guard
/// `pose_at_joint` keeps for tracks) — the clip names the file's node.
///
/// MUT:clip-merge-loses-to-track — asking the track first reds
/// `the_clip_overrides_a_track_on_the_same_joint`; MUT:clip-merge-drops-track —
/// replacing the whole pose reds
/// `a_joint_the_clip_does_not_cover_keeps_its_track`.
pub fn joint_pose(
    played: &BTreeMap<String, Pose>,
    joint: &str,
    tracks: &Tracks,
    clock: Clock,
) -> Pose {
    let base = tracks.pose_at_joint(joint, clock);
    let Some(clip) = played.get(joint) else {
        return base;
    };
    Pose {
        position: clip.position.or(base.position),
        rotate: clip.rotate.or(base.rotate),
        scale: clip.scale.or(base.scale),
        orientation: clip.orientation.or(base.orientation),
    }
}

/// Output row `row` of a channel, as the `width` numbers its path reads:
/// three for translation and scale, four for rotation, the mesh's target
/// count for weights.
fn row(channel: &Channel, row: usize) -> &[f32] {
    &channel.values[row][..channel.width]
}

/// The value row of key `key`: the row itself for LINEAR and STEP, the middle
/// of the three rows (in-tangent, value, out-tangent) for CUBICSPLINE.
fn value_row(channel: &Channel, key: usize) -> &[f32] {
    match channel.interpolation {
        Interpolation::CubicSpline => row(channel, key * 3 + 1),
        Interpolation::Linear | Interpolation::Step => row(channel, key),
    }
}

/// What one channel says at `seconds`, as its `width` numbers: the key before
/// the clock and the key after, read by the sampler's interpolation.
///
/// The clock is clamped to the key range — before the first key the first key
/// stands, past the last the last (the native renderer's answer: bevy samples
/// the curve with `sample_clamped`, so a paused player seeked past the end
/// holds the last key; see the module docs). STEP holds the key that preceded
/// the interval; LINEAR lerps, and a rotation is slerped by
/// `midori_anim_core::slerp` — never component-wise, which shortens the
/// quaternion and turns the joint by an angle nobody asked for. CUBICSPLINE
/// reads the specification's Hermite polynomial (the module docs carry the
/// formula and the source); a rotation's result is normalized by the caller,
/// which is what glTF 2.0 says to do after interpolating the components.
///
/// MUT:clip-times-wrap-to-first — answering the first key past the last reds
/// `the_repository_s_clip_scene_plays_its_named_clip`; MUT:clip-step-uses-linear
/// — STEP falling into the lerp reds `a_step_sampler_holds_the_previous_key`;
/// MUT:clip-slerp-replaced-by-lerp — a component lerp reds
/// `a_rotation_channel_slerps_between_its_quaternions` (the quarter-way
/// assertion; the midpoint of two unit quaternions is the same both ways);
/// MUT:clip-cubic-reads-linear — falling into the linear arm reds
/// `a_cubic_spline_key_is_the_specifications_hermite_polynomial`.
fn sample_channel(channel: &Channel, seconds: f64) -> Vec<f32> {
    let times = &channel.times;
    let last = times.len() - 1;
    // A NaN clock is not a position; the first key is the answer, the way
    // `at_time_with` answers a non-finite time.
    if seconds.is_nan() || seconds <= f64::from(times[0]) {
        return value_row(channel, 0).to_vec();
    }
    if seconds >= f64::from(times[last]) {
        return value_row(channel, last).to_vec();
    }
    // The segment the clock falls in, by binary search: times are validated
    // strictly increasing, so `times[low] <= seconds < times[high]`.
    let mut low = 0usize;
    let mut high = last;
    while high - low > 1 {
        let middle = (low + high) / 2;
        if f64::from(times[middle]) <= seconds {
            low = middle;
        } else {
            high = middle;
        }
    }
    let from = value_row(channel, low);
    let start = f64::from(times[low]);
    let length = f64::from(times[high]) - start;
    match channel.interpolation {
        Interpolation::Step => from.to_vec(),
        Interpolation::Linear => {
            let to = value_row(channel, high);
            let along = (seconds - start) / length;
            match channel.path {
                ChannelPath::Rotation => {
                    let q = slerp(
                        normalise([
                            f64::from(from[0]),
                            f64::from(from[1]),
                            f64::from(from[2]),
                            f64::from(from[3]),
                        ]),
                        normalise([
                            f64::from(to[0]),
                            f64::from(to[1]),
                            f64::from(to[2]),
                            f64::from(to[3]),
                        ]),
                        along,
                    );
                    q.iter().map(|value| *value as f32).collect()
                }
                _ => (0..channel.width)
                    .map(|slot| lerp(from[slot], to[slot], along))
                    .collect(),
            }
        }
        Interpolation::CubicSpline => {
            let s = (seconds - start) / length;
            let s2 = s * s;
            let s3 = s2 * s;
            // glTF 2.0 Appendix C: the cubic Hermite polynomial, with the
            // start key's OUT-tangent and the next key's IN-tangent, each
            // scaled by the span:
            //   (2s³ - 3s² + 1) v_k + (s³ - 2s² + s) td b_k
            // + (-2s³ + 3s²) v_{k+1} + (s³ - s²) td a_{k+1}.
            let h00 = 2.0 * s3 - 3.0 * s2 + 1.0;
            let h10 = s3 - 2.0 * s2 + s;
            let h01 = -2.0 * s3 + 3.0 * s2;
            let h20 = s3 - s2;
            let to = value_row(channel, high);
            let out = row(channel, low * 3 + 2);
            let arriving = row(channel, high * 3);
            (0..channel.width)
                .map(|slot| {
                    (h00 * f64::from(from[slot])
                        + h10 * length * f64::from(out[slot])
                        + h01 * f64::from(to[slot])
                        + h20 * length * f64::from(arriving[slot])) as f32
                })
                .collect()
        }
    }
}

/// `from` to `to` by `along`, the two spellings of the same number: the keys
/// are f32 and the clock f64, so the arithmetic happens in f64 and the answer
/// comes back as the f32 the pose carries.
fn lerp(from: f32, to: f32, along: f64) -> f32 {
    (f64::from(from) + (f64::from(to) - f64::from(from)) * along) as f32
}

/// The weights a draw takes: the clip's whole array when it plays one, else
/// the document's own `anim.morph` answer.
///
/// Native's order gives the clip the array: `anim.morph` writes
/// `MorphWeights` in `Update`, and bevy's `WeightsCurveEvaluator::commit`
/// overwrites it in `PostUpdate` from the clip's sample
/// (`bevy_animation-0.20.1/src/morph.rs:202-225`). A clip without a `weights`
/// channel says nothing here and the tracks stand.
///
/// MUT:clip-weights-lose-to-track — returning `track` when both answer reds
/// `the_clip_weights_replace_the_document_s_track_whole`.
pub fn weights_of(clip: Option<&[f32]>, track: Vec<f32>) -> Vec<f32> {
    match clip {
        Some(clip) => clip.to_vec(),
        None => track,
    }
}

/// The pose of every glb node at `clock`: a joint's is [`joint_pose`] (the
/// clip over the document's tracks), any other node's is the clip alone — a
/// document track addresses a joint, and glTF's own animation addresses every
/// node.
pub fn node_poses<'a>(
    played: &'a BTreeMap<String, Pose>,
    joints: &'a BTreeSet<String>,
    tracks: &'a Tracks,
    clock: Clock,
) -> impl Fn(&str) -> Pose + 'a {
    move |key| {
        if joints.contains(key) {
            joint_pose(played, key, tracks, clock)
        } else {
            played.get(key).copied().unwrap_or(Pose::STILL)
        }
    }
}

/// The node key of every joint of the file (`skin::joint_key`): the set
/// [`node_poses`] asks the document's tracks for.
pub fn joint_keys(skin: Option<&Skin>) -> BTreeSet<String> {
    skin.map(|skin| {
        (0..skin.joints.len())
            .map(|slot| crate::skin::joint_key(skin, slot))
            .collect()
    })
    .unwrap_or_default()
}

/// The glb's own contribution to a draw's `u_model`: the world matrix of the
/// node drawing mesh 0 in the file's node tree, with the clip's poses laid
/// over the file's locals — a file whose nodes carry static transforms
/// contributes those even where no channel moves them. `Mat4::IDENTITY` when
/// the mesh is skinned (glTF ignores the transform of the node carrying a
/// skinned mesh, and the palette already composes the tree) or when no node
/// draws the mesh.
///
/// MUT:clip-model-ignores-node — returning `Mat4::IDENTITY` here reds
/// `a_clip_driven_parent_chain_reaches_the_model_matrix`;
/// MUT:clip-model-applied-to-skinned — dropping the `skinned` guard reds
/// `a_skinned_mesh_ignores_its_node_transform_and_composes_the_tree`.
pub fn model_matrix(
    nodes: &[Node],
    mesh_node: Option<usize>,
    skinned: bool,
    pose_of: &dyn Fn(&str) -> Pose,
) -> Mat4 {
    if skinned {
        return Mat4::IDENTITY;
    }
    let Some(mesh_node) = mesh_node else {
        return Mat4::IDENTITY;
    };
    if mesh_node >= nodes.len() {
        return Mat4::IDENTITY;
    }
    crate::skin::node_globals(nodes, pose_of)
        .get(mesh_node)
        .copied()
        .unwrap_or(Mat4::IDENTITY)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::gltf::Model;
    use crate::math::Mat4;
    use crate::skin::joint_matrices;

    fn doc(text: &str) -> SceneDocument {
        SceneDocument::from_text(text).unwrap()
    }

    fn no_tracks() -> Tracks {
        Tracks::of(&doc("schema = 1\nid = \"probe\"\n"))
    }

    fn fixture_model() -> Model {
        crate::gltf::read_glb(include_bytes!("../scenes/clip.glb")).unwrap()
    }

    /// A `model.gltf` document spelling the two animation keys as written.
    fn model_doc(animation: Option<&str>, weight: Option<&str>) -> SceneDocument {
        let mut config = String::from("asset = \"clip.glb\"\n");
        if let Some(name) = animation {
            config.push_str(&format!("animation = \"{name}\"\n"));
        }
        if let Some(weight) = weight {
            config.push_str(&format!("animation_weight = {weight}\n"));
        }
        doc(&format!(
            "schema = 1\nid = \"probe\"\n\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\n{config}"
        ))
    }

    fn channel(
        target: &str,
        path: ChannelPath,
        interpolation: Interpolation,
        times: &[f32],
        values: &[[f32; 4]],
    ) -> Channel {
        let width = match path {
            ChannelPath::Translation | ChannelPath::Scale => 3,
            ChannelPath::Rotation => 4,
            // A helper-built weights channel answers the two slots the tests
            // use; the reader's own width comes from the mesh's target count.
            ChannelPath::Weights => 2,
        };
        Channel {
            target: target.to_owned(),
            path,
            interpolation,
            times: times.to_vec(),
            values: values.to_vec(),
            width,
        }
    }

    fn clip(name: &str, channels: Vec<Channel>) -> Vec<Clip> {
        vec![Clip {
            name: Some(name.to_owned()),
            channels,
        }]
    }

    fn with_clip(name: &str, channels: Vec<Channel>, weight: f64) -> Playback {
        let animations = clip(name, channels);
        let text = format!(
            "schema = 1\nid = \"probe\"\n\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"{name}\"\nanimation_weight = {weight}\n"
        );
        Playback::of(&doc(&text), &animations).unwrap()
    }

    fn close_quaternion(got: [f64; 4], want: [f64; 4], what: &str) {
        for i in 0..4 {
            assert!(
                (got[i] - want[i]).abs() < 1e-6,
                "{what}: got {got:?}, want {want:?}"
            );
        }
    }

    fn assert_matrix(got: &Mat4, want: &Mat4, what: &str) {
        // A tolerance, not equality: the clip's keys are f32 (glTF's own
        // width), so a quarter turn's cosines land a last-place off the f64
        // spelling — 5.96e-8 where the exact answer is 0.
        assert!(
            got.0
                .iter()
                .zip(want.0.iter())
                .all(|(a, b)| a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-5)),
            "{what}: got {got:?}, want {want:?}"
        );
    }

    // The repository's own clip scene: `clip.glb`'s `slide` clip, two LINEAR
    // translation keys on arm-b (1,0,0) at 0 s and (3,0,0) at 2 s. The clock
    // reaches the curve, the keys are read at their instants, and the clock
    // clamps at both ends: past 2 s the last key holds, before 0 s the first
    // one — native's answer, whose paused player samples the curve with
    // `sample_clamped` (the module docs say where).
    //
    // MUT:clip-samples-at-zero — sampling at 0 whatever the clock reds the
    // 1s/2s assertions; MUT:clip-times-wrap-to-first — answering the first key
    // at the clamp reds the 2s and 3s assertions.
    #[test]
    fn the_repository_s_clip_scene_plays_its_named_clip() {
        let model = fixture_model();
        let document = doc(include_str!("../scenes/clip-skin.toml"));
        let playback = Playback::of(&document, &model.animations).unwrap();
        assert_eq!(playback.clip_name(), Some("slide"));
        assert!(playback.is_playing());
        let at = |seconds: f64| {
            playback
                .sample(seconds)
                .get("arm-b")
                .and_then(|pose| pose.position)
                .expect("arm-b is the clip's one target")
        };
        let start = at(0.0);
        assert!(
            (start[0] - 1.0).abs() < 1e-6 && start[1].abs() < 1e-6 && start[2].abs() < 1e-6,
            "at 0s arm-b is where the file puts it (1,0,0): {start:?}"
        );
        let middle = at(1.0);
        assert!(
            (middle[0] - 2.0).abs() < 1e-6,
            "at 1s the two keys' midpoint is (2,0,0): {middle:?}"
        );
        let end = at(2.0);
        assert!((end[0] - 3.0).abs() < 1e-6, "at 2s the last key: {end:?}");
        let past = at(3.0);
        assert!(
            (past[0] - 3.0).abs() < 1e-6,
            "past the last key it holds (native's paused player clamps): {past:?}"
        );
        let before = at(-1.0);
        assert!(
            (before[0] - 1.0).abs() < 1e-6,
            "before the first key the first key holds: {before:?}"
        );
    }

    // A LINEAR translation channel: the midpoint is the mean of the keys and
    // the pose carries only the part the channel speaks for — `position` is
    // Some, the other three fields stay None (the field's own rule: a part no
    // channel names is not written over).
    //
    // MUT:clip-linear-holds-first — answering the first key always reds the
    // midpoint; MUT:clip-pose-writes-all-parts — filling rotation or scale
    // reds the None assertions.
    #[test]
    fn a_linear_channel_interpolates_between_its_keys() {
        let playback = with_clip(
            "move",
            vec![channel(
                "arm",
                ChannelPath::Translation,
                Interpolation::Linear,
                &[0.0, 1.0],
                &[[0.0; 4], [4.0, 0.0, 0.0, 0.0]],
            )],
            1.0,
        );
        let quarter = playback.sample(0.25)["arm"];
        assert_eq!(
            quarter.position,
            Some([1.0, 0.0, 0.0]),
            "a quarter of the way"
        );
        assert_eq!(quarter.rotate, None, "no rotation channel speaks");
        assert_eq!(quarter.scale, None, "no scale channel speaks");
        assert_eq!(quarter.orientation, None);
        assert_eq!(
            playback.sample(0.5)["arm"].position,
            Some([2.0, 0.0, 0.0]),
            "half way is the mean"
        );
        assert_eq!(
            playback.sample(1.0)["arm"].position,
            Some([4.0, 0.0, 0.0]),
            "the seam belongs to the key it lands on"
        );
    }

    // STEP holds the key that preceded the interval until the next key
    // begins: 0.999 s still reads the first key and 1 s reads the second.
    // MUT:clip-step-uses-linear — letting STEP fall into the lerp reads 2.5
    // at half a second and reds the first assertion.
    #[test]
    fn a_step_sampler_holds_the_previous_key() {
        let playback = with_clip(
            "step",
            vec![channel(
                "arm",
                ChannelPath::Translation,
                Interpolation::Step,
                &[0.0, 1.0],
                &[[0.0; 4], [5.0, 0.0, 0.0, 0.0]],
            )],
            1.0,
        );
        let at = |seconds: f64| {
            playback.sample(seconds)["arm"]
                .position
                .expect("the channel speaks for the position")
        };
        assert_eq!(
            at(0.5),
            [0.0, 0.0, 0.0],
            "mid-interval the first key stands"
        );
        assert_eq!(at(0.999), [0.0, 0.0, 0.0], "up to the next key");
        assert_eq!(at(1.0), [5.0, 0.0, 0.0], "at the key the second value");
        assert_eq!(at(5.0), [5.0, 0.0, 0.0], "and past the last key it holds");
    }

    // A LINEAR rotation channel is slerped: identity to a quarter turn about
    // y at half a second is a 45-degree turn about y — (0, sin 22.5°, 0,
    // cos 22.5°) = (0, 0.382683, 0, 0.923880). A component-wise lerp of the
    // same keys answers (0, 0.353553, 0, 0.707107) normalised, which is 0.29
    // off in y — measured by the mutation lane. A single key is returned
    // whole and normalised (2 on w is the identity, not a length-2 whatever).
    //
    // MUT:clip-slerp-replaced-by-lerp — a component lerp reds the quarter-way
    // assertion (the midpoint is the same either way for two unit
    // quaternions); MUT:clip-rotation-not-normalised — dropping normalise()
    // reds the single-key assertion.
    #[test]
    fn a_rotation_channel_slerps_between_its_quaternions() {
        let half = std::f64::consts::FRAC_1_SQRT_2 as f32;
        let playback = with_clip(
            "turn",
            vec![channel(
                "arm",
                ChannelPath::Rotation,
                Interpolation::Linear,
                &[0.0, 1.0],
                &[[0.0, 0.0, 0.0, 1.0], [0.0, half, 0.0, half]],
            )],
            1.0,
        );
        let middle = playback.sample(0.5)["arm"]
            .orientation
            .expect("the channel speaks for the orientation");
        let angle = std::f64::consts::FRAC_PI_8;
        close_quaternion(
            middle,
            [0.0, angle.sin(), 0.0, angle.cos()],
            "45 degrees about y at half a second",
        );
        assert!(
            (middle[1] - 0.382_683_43).abs() < 1e-5,
            "a slerp, not a normalised component lerp (0.353553): {middle:?}"
        );
        // Quarter of the way, where a slerp and a normalised component lerp
        // part company: 22.5 degrees is (0, sin 11.25°, 0, cos 11.25°) =
        // (0, 0.195090, 0, 0.980785). The mutation lane measured the MIDPOINT
        // of two unit quaternions is the same answer both ways (the sum of
        // identity and a quarter turn normalises to the 45-degree turn), so
        // the midpoint assertion above cannot tell them apart; this one can.
        let quarter = playback.sample(0.25)["arm"]
            .orientation
            .expect("the channel speaks for the orientation");
        let sixteenth = std::f64::consts::FRAC_PI_8 / 2.0;
        close_quaternion(
            quarter,
            [0.0, sixteenth.sin(), 0.0, sixteenth.cos()],
            "22.5 degrees about y at a quarter of a second",
        );
        let seam = playback.sample(1.0)["arm"].orientation.expect("the seam");
        close_quaternion(
            seam,
            [0.0, half as f64, 0.0, half as f64],
            "the last key at 1s",
        );

        // One key, written twice as long: the sample is normalised.
        let single = with_clip(
            "still",
            vec![channel(
                "arm",
                ChannelPath::Rotation,
                Interpolation::Linear,
                &[0.0],
                &[[0.0, 0.0, 0.0, 2.0]],
            )],
            1.0,
        );
        close_quaternion(
            single.sample(0.5)["arm"].orientation.expect("one key"),
            [0.0, 0.0, 0.0, 1.0],
            "a non-unit key is normalised on sample",
        );
    }

    // The stored four numbers are (x, y, z, w) all the way to the palette: a
    // quarter turn about z written as (0, 0, √½, √½) turns arm-a (at (0,1,0))
    // a quarter about its own origin, whose palette — world times inverse
    // bind — is the same turn about (0,1,0) that `skin`'s own turn test
    // computes by hand: [[0,1,0,0],[-1,0,0,0],[0,0,1,0],[1,1,0,1]]. A reader
    // that read the keys as (x, y, z, w) but wrote them as (w, x, y, z), or
    // swapped y and z, lands on a turn about another axis and reds the matrix.
    //
    // MUT:clip-quaternion-reordered — writing the sample's q as
    // [q[3], q[0], q[1], q[2]] reds the matrix;
    // MUT:clip-merge-drops-orientation — merging the base's orientation
    // instead of the clip's reds it too.
    #[test]
    fn a_rotation_channel_turns_the_joint_about_its_axis() {
        let half = std::f64::consts::FRAC_1_SQRT_2 as f32;
        let playback = with_clip(
            "turn",
            vec![channel(
                "arm-a",
                ChannelPath::Rotation,
                Interpolation::Linear,
                &[0.0, 1.0],
                &[[0.0, 0.0, 0.0, 1.0], [0.0, 0.0, half, half]],
            )],
            1.0,
        );
        let model = fixture_model();
        let skin = model.skin.unwrap();
        let tracks = no_tracks();
        let clock = Clock::from(1.5);
        let played = playback.sample(1.5);
        let palette = joint_matrices(&skin, &|joint| joint_pose(&played, joint, &tracks, clock));
        let want = Mat4([
            [0.0, 1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [1.0, 1.0, 0.0, 1.0],
        ]);
        assert_matrix(&palette[0], &want, "arm-a turned a quarter about z");
        assert_matrix(&palette[1], &want, "arm-b carried by its parent's turn");
    }

    // A name the file does not carry plays nothing and is no error: native's
    // `play_model_animations` looks the name up in the loaded glTF's
    // `named_animations` and, when it finds none, `continue`s (re-issuing the
    // load). An unnamed clip cannot be chosen either — `animation = ""` names
    // no named clip.
    //
    // MUT:clip-unknown-name-plays-first — falling back to the first clip reds
    // the is_playing assertion; MUT:clip-unnamed-clip-chosen-empty-name —
    // matching an unnamed clip on "" reds the unnamed assertion.
    #[test]
    fn an_unknown_clip_name_plays_nothing() {
        let model = fixture_model();
        let missing = Playback::of(&model_doc(Some("missing"), None), &model.animations).unwrap();
        assert!(!missing.is_playing());
        assert_eq!(missing.clip_name(), None);
        assert!(
            missing.sample(1.0).is_empty(),
            "a name the file does not carry plays nothing (native continues past it)"
        );
        let unnamed = vec![Clip {
            name: None,
            channels: vec![channel(
                "arm",
                ChannelPath::Translation,
                Interpolation::Linear,
                &[0.0],
                &[[1.0, 0.0, 0.0, 0.0]],
            )],
        }];
        let empty = Playback::of(&model_doc(Some(""), None), &unnamed).unwrap();
        assert!(
            empty.sample(0.0).is_empty(),
            "an unnamed clip cannot be chosen"
        );
    }

    // A document that writes no `animation` plays nothing at all — not the
    // file's first clip — and its `data-clip` is empty.
    //
    // MUT:clip-defaults-to-first — picking the first clip when none is named
    // reds the empty-sample assertion.
    #[test]
    fn a_document_without_animation_plays_nothing() {
        let model = fixture_model();
        let bare = Playback::of(&model_doc(None, None), &model.animations).unwrap();
        assert!(!bare.is_playing());
        assert_eq!(bare.clip_name(), None);
        assert!(
            bare.sample(0.0).is_empty(),
            "no animation key: nothing plays"
        );
        // The shipped skin scene names no clip either, and its glb has none.
        let skin = doc(include_str!("../scenes/cube-skin.toml"));
        let playback = Playback::of(&skin, &model.animations).unwrap();
        assert!(!playback.is_playing());
    }

    // A weight of zero holds the bind pose: native's `setEffectiveWeight(0)`
    // and bevy's `weight == 0.0` skip the clip, so the pose stops sampling and
    // the file's node tree stands. Weight 0.5 plays the clip WHOLE: one clip
    // is the whole mixer, the same answer three.js's single action gives and
    // native's one-node graph gives.
    //
    // MUT:clip-weight-zero-plays — dropping the weight guard makes the zero
    // case sample and reds the first assertion; MUT:clip-weight-half-skipped —
    // treating a weight other than 1 as silent reds the half-weight assertion;
    // MUT:clip-clip-name-ignores-weight — publishing the name at weight zero
    // reds the clip_name assertion.
    #[test]
    fn a_weight_of_zero_holds_the_bind_pose_and_half_plays_whole() {
        let channels = vec![channel(
            "arm",
            ChannelPath::Translation,
            Interpolation::Linear,
            &[0.0, 1.0],
            &[[0.0; 4], [4.0, 0.0, 0.0, 0.0]],
        )];
        let zero = with_clip("move", channels.clone(), 0.0);
        assert!(!zero.is_playing());
        assert_eq!(
            zero.clip_name(),
            None,
            "nothing plays, so data-clip says so"
        );
        assert!(
            zero.sample(0.5).is_empty(),
            "a weight of zero holds the bind pose by not sampling"
        );
        let half = with_clip("move", channels.clone(), 0.5);
        let whole = with_clip("move", channels, 1.0);
        assert!(half.is_playing());
        assert_eq!(half.clip_name(), Some("move"));
        assert_eq!(
            half.sample(0.5),
            whole.sample(0.5),
            "one clip is the whole mixer: a weight of 0.5 plays it whole"
        );
        assert_eq!(
            half.sample(0.5)["arm"].position,
            Some([2.0, 0.0, 0.0]),
            "and that whole answer is the curve's"
        );
    }

    // `animation_weight` is native's `look_issue`: a share of the mix from 0
    // to 1 (a negative, a NaN, an infinity and a value past 1 are all refused),
    // it weighs an `animation` clip and nothing else (0.5 beside no animation
    // is refused), and both keys have to be the types the document means.
    //
    // MUT:clip-weight-range-unchecked — dropping the range test reds the four
    // weight rows; MUT:clip-weight-without-animation-accepted — dropping the
    // pair test reds the no-animation row; MUT:clip-weight-type-defaulted —
    // reading a non-number weight as the default 1.0 reds the string row.
    #[test]
    fn an_animation_weight_outside_the_share_is_refused_by_name() {
        let model = fixture_model();
        for weight in ["2.0", "-0.5", "nan", "inf"] {
            let error = Playback::of(&model_doc(Some("slide"), Some(weight)), &model.animations)
                .unwrap_err();
            assert!(
                error.contains("`animation_weight` is a share of the mix, from 0 to 1"),
                "{weight}: {error}"
            );
            assert!(error.contains("`m`"), "the refusal names the node: {error}");
        }
        let error = Playback::of(&model_doc(None, Some("0.5")), &model.animations).unwrap_err();
        assert!(
            error.contains("weighs an `animation` clip and nothing else"),
            "{error}"
        );
        let error = Playback::of(
            &model_doc(Some("slide"), Some("\"half\"")),
            &model.animations,
        )
        .unwrap_err();
        assert!(error.contains("is not a number"), "{error}");
        let not_a_name = doc(concat!(
            "schema = 1\nid = \"typed\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"clip.glb\"\nanimation = 5\n",
        ));
        let error = Playback::of(&not_a_name, &model.animations).unwrap_err();
        assert!(error.contains("`animation` is not a string"), "{error}");
    }

    // One component plays one clip over one shared palette, so two
    // `model.gltf` nodes have to ask for the same thing — `asset::glb_url_of`
    // refuses two glb files the same way. The same clip named twice is fine.
    //
    // MUT:clip-two-models-crossed — dropping the divergence test reds the
    // refusal assertion.

    // The same clip at two different weights is still two playbacks over one
    // shared palette: a weight is a share of a mix with one member, so the
    // reader refuses the pair rather than averaging. Both names are in the
    // message, and now both weights are too.
    //
    // MUT:clip-weight-mix-accepted — averaging the weights into one playback
    // reds the unwrap_err().
    #[test]
    fn two_models_at_different_weights_are_refused() {
        let model = fixture_model();
        let doc = |first_weight: &str, second_weight: &str| {
            let mut text = String::from("schema = 1\nid = \"same\"\n\n");
            for (id, weight) in [("a", first_weight), ("b", second_weight)] {
                text.push_str(&format!(
                    "[[nodes]]\nid = \"{id}\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\nanimation_weight = {weight}\n\n",
                ));
            }
            doc(&text)
        };
        assert!(Playback::of(&doc("1.0", "1.0"), &model.animations).is_ok());
        let error = Playback::of(&doc("1.0", "0.5"), &model.animations).unwrap_err();
        assert!(
            error.contains("different animations or weights")
                && error.contains("0.5")
                && error.contains("1"),
            "both weights are named: {error}"
        );
    }

    #[test]
    fn two_models_asking_for_different_clips_are_refused() {
        let model = fixture_model();
        let same = doc(concat!(
            "schema = 1\nid = \"same\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\n",
        ));
        assert!(Playback::of(&same, &model.animations).is_ok());
        let two = doc(concat!(
            "schema = 1\nid = \"two\"\n\n",
            "[[nodes]]\nid = \"a\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\n\n",
            "[[nodes]]\nid = \"b\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\n",
        ));
        let error = Playback::of(&two, &model.animations).unwrap_err();
        assert!(error.contains("different animations or weights"), "{error}");
    }

    // The seam's priority: where the clip and a document track both speak for
    // a joint the clip wins (playing a clip is asking for it), and the part it
    // speaks for is the whole component — the clip's translation of arm-b at
    // 1 s is (2,0,0), not the track's z = 9.
    //
    // MUT:clip-merge-loses-to-track — letting the track override the clip reds
    // the position assertion.
    #[test]
    fn the_clip_overrides_a_track_on_the_same_joint() {
        let model = fixture_model();
        let document = doc(concat!(
            "schema = 1\nid = \"seam\"\n\n",
            "[[nodes]]\nid = \"skin\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\n\n",
            "[[nodes]]\nid = \"slide-z\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-b\"\naxis = \"z\"\nkeys = [[0.0, 9.0]]\n",
        ));
        let playback = Playback::of(&document, &model.animations).unwrap();
        let tracks = Tracks::of(&document);
        let clock = Clock::from(1.0);
        let track = tracks.pose_at_joint("arm-b", clock);
        assert_eq!(
            track.position,
            Some([0.0, 0.0, 9.0]),
            "the track alone moves arm-b's z"
        );
        let played = playback.sample(1.0);
        let pose = joint_pose(&played, "arm-b", &tracks, clock);
        assert_eq!(
            pose.position,
            Some([2.0, 0.0, 0.0]),
            "the clip's translation wins whole"
        );
    }

    // A joint the clip does not cover keeps the track's answer, part by part,
    // and a joint neither names is STILL — so the palette leaves it where the
    // file's node tree binds it. The clip drives arm-b; a track drives arm-a.
    //
    // MUT:clip-merge-drops-track — replacing the whole pose with the clip's
    // answer reds the scale assertion (the same joint's uncovered part).
    #[test]
    fn a_joint_the_clip_does_not_cover_keeps_its_track() {
        let model = fixture_model();
        let document = doc(concat!(
            "schema = 1\nid = \"seam\"\n\n",
            "[[nodes]]\nid = \"skin\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"slide\"\n\n",
            "[[nodes]]\nid = \"push-a\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-a\"\naxis = \"x\"\nkeys = [[0.0, 9.0]]\n",
            "\n[[nodes]]\nid = \"grow-b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-b\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 3.0]]\n",
        ));
        let playback = Playback::of(&document, &model.animations).unwrap();
        let tracks = Tracks::of(&document);
        let clock = Clock::from(1.0);
        let played = playback.sample(1.0);
        assert!(
            !played.contains_key("arm-a"),
            "the clip covers arm-b and nothing else"
        );
        let covered = joint_pose(&played, "arm-b", &tracks, clock);
        assert_eq!(covered.position, Some([2.0, 0.0, 0.0]), "the clip's joint");
        assert_eq!(
            covered.scale,
            Some([3.0, 1.0, 1.0]),
            "the part of the same joint the clip does not cover keeps its track"
        );
        let uncovered = joint_pose(&played, "arm-a", &tracks, clock);
        assert_eq!(
            uncovered.position,
            Some([9.0, 0.0, 0.0]),
            "the track's joint keeps its track"
        );
        let untouched = joint_pose(&played, "arm-c", &tracks, clock);
        assert_eq!(untouched, Pose::STILL, "a joint neither names stays bound");
    }

    // The whole chain: `clip.glb`'s skin sampled through the clip and the
    // tracks answers the palette the GPU uploads. At 1 s arm-b stands at
    // (2,0,0), a +1 shift on its bind (1,1,0), so its palette is T(1,0,0) and
    // arm-a — the joint the clip does not name — stays the identity. At 2 s the
    // shift is +2; at 3 s (past the last key) it is still +2; at 0 s it is the
    // bind pose, the identity for both.
    //
    // MUT:clip-palette-drops-clip — handing the palette STILL joins nothing
    // and reds the 1s assertion (and arm-a's identity with it).
    #[test]
    fn the_clip_pose_reaches_the_palette_through_the_skin() {
        let model = fixture_model();
        let document = doc(include_str!("../scenes/clip-skin.toml"));
        let playback = Playback::of(&document, &model.animations).unwrap();
        let skin = model.skin.unwrap();
        let tracks = no_tracks();
        let palette_at = |seconds: f64| {
            let clock = Clock::from(seconds);
            let played = playback.sample(seconds);
            joint_matrices(&skin, &|joint| joint_pose(&played, joint, &tracks, clock))
        };
        let translated = |x: f32| Mat4::trs([x, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        let start = palette_at(0.0);
        assert_matrix(&start[0], &Mat4::IDENTITY, "arm-a at 0s is the bind pose");
        assert_matrix(&start[1], &Mat4::IDENTITY, "arm-b at 0s is the bind pose");
        let one = palette_at(1.0);
        assert_matrix(&one[0], &Mat4::IDENTITY, "arm-a is not the clip's target");
        assert_matrix(&one[1], &translated(1.0), "arm-b is +1 on its bind at 1s");
        let two = palette_at(2.0);
        assert_matrix(&two[1], &translated(2.0), "arm-b is +2 on its bind at 2s");
        let past = palette_at(3.0);
        assert_matrix(
            &past[1],
            &translated(2.0),
            "past the last key the last key's palette stands",
        );
    }

    // A clip's target space is the glb, not the document: a document node
    // that happens to claim a joint's name silences a TRACK on it
    // (`Tracks::pose_at_joint`), but the clip names the file's node and still
    // poses it — the joint's name is not the document's to take away.
    //
    // MUT:clip-merge-uses-pose-at — asking `pose_at` instead of
    // `joint_pose`/`pose_at_joint`'s rule keeps the track's silence and reds
    // the clip assertion here or the track test above.
    #[test]
    fn a_clip_still_poses_a_joint_whose_name_a_document_node_claims() {
        let half = std::f64::consts::FRAC_1_SQRT_2 as f32;
        let document = doc(concat!(
            "schema = 1\nid = \"names\"\n\n",
            "[[nodes]]\nid = \"skin\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"clip.glb\"\nanimation = \"turn\"\n\n",
            "[[nodes]]\nid = \"arm-b\"\nkind = \"light.ambient\"\n",
            "\n[[nodes]]\nid = \"push-b\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"arm-b\"\naxis = \"x\"\nkeys = [[0.0, 9.0]]\n",
        ));
        let animations = clip(
            "turn",
            vec![channel(
                "arm-b",
                ChannelPath::Rotation,
                Interpolation::Linear,
                &[0.0],
                &[[0.0, 0.0, half, half]],
            )],
        );
        let playback = Playback::of(&document, &animations).unwrap();
        let tracks = Tracks::of(&document);
        let clock = Clock::from(1.0);
        assert_eq!(
            tracks.pose_at_joint("arm-b", clock),
            Pose::STILL,
            "the document node claims the name, so the track namespace is silent"
        );
        assert_eq!(
            tracks.pose_at("arm-b", clock).position,
            Some([9.0, 0.0, 0.0]),
            "the track itself still addresses the document namespace"
        );
        let pose = joint_pose(&playback.sample(1.0), "arm-b", &tracks, clock);
        assert_eq!(
            pose.position, None,
            "the track stays out of the joint, and the clip covers the orientation"
        );
        assert!(
            pose.orientation.is_some(),
            "the clip still names the file's node"
        );
    }

    // A CUBICSPLINE sampler's output is three rows a key — in-tangent, value,
    // out-tangent — and the sample between keys is glTF 2.0 Appendix C's
    // Hermite polynomial:
    //   (2s³-3s²+1) v_k + (s³-2s²+s) td b_k + (-2s³+3s²) v_{k+1} + (s³-s²) td a_{k+1}.
    // Two keys at 0 s and 2 s with values (0,0,0) and (2,0,0), and an
    // out-tangent of (2,0,0) on the first key: at 1 s the value is 1.5 where
    // the straight line would read 1.0, and at 0.5 s it is 0.875 where the
    // line reads 0.5. The ends clamp to the value rows (0 at 0 s, 2 at 2 s and
    // past it).
    //
    // MUT:clip-cubic-reads-linear — falling into the linear arm reds the 1 s
    // (1.0) and 0.5 s (0.5) assertions.
    #[test]
    fn a_cubic_spline_key_is_the_specifications_hermite_polynomial() {
        let playback = with_clip(
            "swing",
            vec![channel(
                "arm",
                ChannelPath::Translation,
                Interpolation::CubicSpline,
                &[0.0, 2.0],
                &[
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [2.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [2.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                ],
            )],
            1.0,
        );
        let at = |seconds: f64| playback.sample(seconds)["arm"].position.unwrap();
        let midpoint = at(1.0);
        assert!((midpoint[0] - 1.5).abs() < 1e-6, "1 s is 1.5: {midpoint:?}");
        let quarter = at(0.5);
        assert!(
            (quarter[0] - 0.875).abs() < 1e-6,
            "0.5 s is 0.875: {quarter:?}"
        );
        assert_eq!(at(0.0)[0], 0.0, "the first key's value row");
        assert_eq!(at(2.0)[0], 2.0, "the last key's value row");
        assert_eq!(at(5.0)[0], 2.0, "and past it the last key holds");
    }

    // A single-key CUBICSPLINE channel has no segment to ride: the sample is
    // that key's VALUE row (the middle of its three), before and past the key.
    //
    // MUT:cubic-single-key-wrong-row — taking the in-tangent row (`key*3`)
    // instead of the value row (`key*3+1`) reds both assertions.
    #[test]
    fn a_single_key_cubic_spline_reads_the_value_row() {
        let playback = with_clip(
            "hold",
            vec![channel(
                "arm",
                ChannelPath::Translation,
                Interpolation::CubicSpline,
                &[1.0],
                &[
                    [0.0, 0.0, 0.0, 0.0],
                    [4.0, 0.0, 0.0, 0.0],
                    [8.0, 0.0, 0.0, 0.0],
                ],
            )],
            1.0,
        );
        let at = |seconds: f64| playback.sample(seconds)["arm"].position.unwrap();
        assert_eq!(
            at(0.0)[0],
            4.0,
            "the single key's value, not its in-tangent"
        );
        assert_eq!(at(1.0)[0], 4.0);
        assert_eq!(at(9.0)[0], 4.0, "clamped past the key");
    }

    // A CUBICSPLINE weights channel rides the same Hermite polynomial per
    // target: two targets, two keys, three rows a key. The middle of the ride
    // is the Hermite answer per component, and the whole array replaces the
    // document's answer at once.
    //
    // MUT:cubic-weights-linearised — riding the weights as a LINEAR ramp reds
    // the midpoint assertion.
    #[test]
    fn a_cubic_spline_weights_channel_rides_its_own_hermite() {
        let playback = with_clip(
            "swell",
            vec![channel(
                "arm",
                ChannelPath::Weights,
                Interpolation::CubicSpline,
                &[0.0, 2.0],
                &[
                    // key 0: in, value, out (two targets a row)
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                    [1.0, 0.5, 0.0, 0.0],
                    // key 1: in, value, out
                    [0.0, 0.0, 0.0, 0.0],
                    [1.0, 0.5, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 0.0],
                ],
            )],
            1.0,
        );
        // The out-tangent of key 0 is (1, 0.5) over a 2 s span while the
        // in-tangent of key 1 is zero, so the Hermite at the quarter point is
        // 0.140625·2·1 + 0.15625·1 = 0.4375 per target — past the linear 0.25:
        // that gap is the pin (0.21875 for the second target).
        let quarter = playback.weights(0.5).expect("a weights channel");
        assert!(
            (quarter[0] - 0.4375).abs() < 1e-6 && (quarter[1] - 0.21875).abs() < 1e-6,
            "the quarter point rides the tangents: {quarter:?}"
        );
        let start = playback.weights(0.0).expect("the first key");
        assert_eq!(start, vec![0.0, 0.0]);
        let end = playback.weights(2.0).expect("the last key");
        assert_eq!(end, vec![1.0, 0.5]);
    }

    // A CUBICSPLINE rotation is the same component-wise Hermite polynomial,
    // then normalised (glTF 2.0: quaternions are renormalized after
    // interpolating their components; bevy's CubicRotationCurve does the
    // same). Identity at 0 s to a quarter turn about z at 1 s, with a +0.5 z
    // out-tangent on the first key and a -0.5 z in-tangent on the second: at
    // 0.5 s the raw components are z = 0.4785534, w = 0.8535534 and the unit
    // answer is z = 0.4890417, w = 0.8722604 (29.28 degrees), where a LINEAR
    // slerp of the two keys is 22.5 degrees (0.3826834, 0.9238795).
    //
    // MUT:clip-cubic-rotation-slerped — a slerp of the two values reds the
    // 0.4890 assertion; MUT:clip-cubic-rotation-not-normalised — returning
    // the raw components reds the unit-length assertion.
    #[test]
    fn a_cubic_spline_rotation_is_component_wise_then_normalised() {
        let half = std::f64::consts::FRAC_1_SQRT_2;
        let playback = with_clip(
            "twist",
            vec![channel(
                "arm",
                ChannelPath::Rotation,
                Interpolation::CubicSpline,
                &[0.0, 1.0],
                &[
                    [0.0, 0.0, 0.0, 0.0],
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.0, 0.5, 0.0],
                    [0.0, 0.0, -0.5, 0.0],
                    [0.0, 0.0, half as f32, half as f32],
                    [0.0, 0.0, 0.0, 0.0],
                ],
            )],
            1.0,
        );
        let q = playback.sample(0.5)["arm"].orientation.unwrap();
        let length = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
        assert!((length - 1.0).abs() < 1e-9, "unit length: {q:?}");
        assert!(
            (q[2] - 0.489_041_7).abs() < 1e-5 && (q[3] - 0.872_260_4).abs() < 1e-5,
            "29.28 degrees, not the 22.5-degree slerp: {q:?}"
        );
        assert!((q[2] - 0.382_683_4).abs() > 0.05, "not a slerp: {q:?}");
        close_quaternion(
            playback.sample(0.0)["arm"].orientation.unwrap(),
            [0.0, 0.0, 0.0, 1.0],
            "the first key",
        );
    }

    // `clip.glb`'s `grow` clip: a LINEAR `weights` channel on `body` (the
    // non-joint node that draws the mesh), two keys of TWO weights a key —
    // [0, 0] at 0 s and [1, 0.5] at 2 s. A weights sample is one whole array;
    // it is not a pose part, so `sample()` stays empty, and the vector clamps
    // past the last key the way every other channel does.
    //
    // MUT:clip-weights-ignored — answering `None` reds the first assertion;
    // MUT:clip-weights-unclamped — not clamping past the last key reds the 3 s
    // assertion.
    #[test]
    fn the_repository_s_grow_clip_reads_its_whole_weight_array() {
        let model = fixture_model();
        let document = doc(include_str!("../scenes/clip-morph.toml"));
        let playback = Playback::of(&document, &model.animations).unwrap();
        assert_eq!(playback.clip_name(), Some("grow"));
        assert_eq!(playback.weights(0.0), Some(vec![0.0, 0.0]));
        let middle = playback.weights(1.0).expect("a weights channel");
        assert!(
            (middle[0] - 0.5).abs() < 1e-6 && (middle[1] - 0.25).abs() < 1e-6,
            "the two targets' midpoint: {middle:?}"
        );
        let end = playback.weights(2.0).expect("the last key");
        assert!(
            (end[0] - 1.0).abs() < 1e-6 && (end[1] - 0.5).abs() < 1e-6,
            "{end:?}"
        );
        let past = playback.weights(3.0).expect("clamped");
        assert!(
            (past[0] - 1.0).abs() < 1e-6 && (past[1] - 0.5).abs() < 1e-6,
            "{past:?}"
        );
        assert!(
            playback.sample(1.0).is_empty(),
            "a weights channel is not a pose part"
        );
        // A clip with no weights channel answers none.
        let slide = model_doc(Some("slide"), None);
        assert_eq!(
            Playback::of(&slide, &model.animations)
                .unwrap()
                .weights(1.0),
            None
        );
        // And a weight of zero holds the bind pose by not sampling at all.
        let zero = with_clip(
            "grow",
            vec![channel(
                "body",
                ChannelPath::Weights,
                Interpolation::Linear,
                &[0.0],
                &[[1.0, 0.5, 0.0, 0.0]],
            )],
            0.0,
        );
        assert_eq!(zero.weights(0.0), None);
    }

    // The clip's weights and a document's `anim.morph` both speak for the
    // mesh: the clip wins over the WHOLE array (native's order: `anim.morph`
    // writes MorphWeights in Update, bevy's animate_targets overwrites it from
    // the clip in PostUpdate), and a clip without a weights channel leaves the
    // tracks' answer standing.
    //
    // MUT:clip-weights-lose-to-track — returning the track's array when both
    // answer reds the 1 s assertion.
    #[test]
    fn the_clip_weights_replace_the_document_s_track_whole() {
        let model = fixture_model();
        let targets = model.mesh.morph_targets.clone();
        let text = concat!(
            "schema = 1\nid = \"both\"\n\n",
            "[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"clip.glb\"\nanimation = \"grow\"\n\n",
            "[[nodes]]\nid = \"lift\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"m\"\ntarget_name = \"tall\"\nkeys = [[0.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"spread\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"m\"\ntarget_name = \"wide\"\nkeys = [[0.0, 1.0]]\n",
        );
        let document = doc(text);
        let morphs = crate::morph::Morphs::of(&document);
        let tracks = morphs.weights_at("m", 1.0, &targets);
        assert_eq!(tracks.len(), 2, "two targets, two document tracks");
        assert!(
            (tracks[0] - 1.0).abs() < 1e-6 && (tracks[1] - 1.0).abs() < 1e-6,
            "the document drives both targets to 1: {tracks:?}"
        );
        let playback = Playback::of(&document, &model.animations).unwrap();
        let clip = playback.weights(1.0);
        let merged = weights_of(clip.as_deref(), tracks.clone());
        assert!(
            (merged[0] - 0.5).abs() < 1e-6 && (merged[1] - 0.25).abs() < 1e-6,
            "the clip's whole array wins: {merged:?}"
        );
        // With no clip weights, the tracks stand untouched.
        assert_eq!(weights_of(None, tracks.clone()), tracks);
    }

    // A clip that moves the glb's NODE TREE, not just a skin: `clip-node.glb`
    // is an unskinned cube under `rig` (1,0,0) -> `mid` (2,0,0) -> `body`
    // (0,3,0), and its `swing` clip is a CUBICSPLINE translation on the root
    // (values (1,0,0) and (3,0,0) at 0 and 2 s, +2 / -2 tangents). The file's
    // own bind pose puts the mesh at (3,3,0); at 1 s the root's spline stands
    // at x = 3 (where the straight line would read 2), so the chain puts the
    // mesh at (5,3,0), and the document's [nodes.transform] y = -3 puts the
    // draw's u_model at (5,0,0).
    //
    // MUT:clip-model-ignores-node — answering identity for the glb's
    // contribution reds the 5.0 assertions (the document leaves x at 0);
    // MUT:clip-cubic-reads-linear — the 1 s root would be 2, putting the mesh
    // at x = 4.
    #[test]
    fn a_clip_driven_parent_chain_reaches_the_model_matrix() {
        let model = crate::gltf::read_glb(include_bytes!("../scenes/clip-node.glb")).unwrap();
        let document = doc(include_str!("../scenes/clip-node.toml"));
        let playback = Playback::of(&document, &model.animations).unwrap();
        let globals_at = |seconds: f64| {
            let played = playback.sample(seconds);
            let pose_of = |key: &str| played.get(key).copied().unwrap_or(Pose::STILL);
            model_matrix(&model.nodes, model.mesh_node, false, &pose_of)
        };
        let at = |seconds: f64| globals_at(seconds).0[3];
        assert_eq!(
            at(0.0),
            [3.0, 3.0, 0.0, 1.0],
            "bind pose: rig 1 + mid 2, body 3"
        );
        assert_eq!(at(1.0), [5.0, 3.0, 0.0, 1.0], "1 s: root 3 + mid 2");
        assert_eq!(at(2.0), [5.0, 3.0, 0.0, 1.0], "2 s: the last key");
        // The document's own transform goes on top: y = -3 drops the chain
        // three units, so u_model's translation is (5, 0, 0) at 1 s.
        let frame = crate::scene::frame(
            &document,
            1.0,
            &|_| Pose::STILL,
            &|_| Vec::new(),
            &|_| Vec::new(),
            &|_| globals_at(1.0),
        );
        assert_eq!(frame.draws.len(), 1);
        // The document carries a quarter turn about z, so the order of the
        // two factors is observable: document x glb puts the glb translation
        // (5,3,0) through the turn (to (-3,5,0)) before the document's own
        // (0,-3,0), landing at (-3,2,0); the other order would land at (8,3,0).
        let translation = frame.draws[0].model[3];
        assert!(
            (translation[0] + 3.0).abs() < 1e-4
                && (translation[1] - 2.0).abs() < 1e-4
                && translation[2].abs() < 1e-4,
            "document rotation first, then the document's own: {translation:?}"
        );
    }

    // A skinned mesh's node transform is ignored (glTF's skinned-mesh rule and
    // bevy's vertex stage both take the joint palette instead), so the glb's
    // own model contribution is the identity even when the clip moves the
    // mesh node; and a clip that moves a non-joint ANCESTOR of a joint moves
    // the joint through the palette's tree walk, because the palette asks for
    // every node's pose, not only the joints'.
    //
    // MUT:clip-model-applied-to-skinned — dropping the skinned guard reds the
    // identity assertion; MUT:palette-asks-joints-only — skipping non-joint
    // nodes reds the ancestor's translation.
    #[test]
    fn a_skinned_mesh_ignores_its_node_transform_and_composes_the_tree() {
        let model = fixture_model();
        let moved_body = |key: &str| {
            if key == "body" {
                Pose {
                    position: Some([4.0, 0.0, 0.0]),
                    ..Pose::STILL
                }
            } else {
                Pose::STILL
            }
        };
        assert_eq!(
            model_matrix(&model.nodes, model.mesh_node, true, &moved_body),
            Mat4::IDENTITY,
            "a skinned mesh's node transform is ignored"
        );
        // The clip moves the non-joint root `rig`; both joints hang under it,
        // so both palettes are a +5 x translation in world (bind arithmetic:
        // arm-a at (0,1,0) then IBM T(0,-1,0)).
        let skin = model.skin.clone().unwrap();
        let played: BTreeMap<String, Pose> = [(
            "rig".to_owned(),
            Pose {
                position: Some([5.0, 0.0, 0.0]),
                ..Pose::STILL
            },
        )]
        .into_iter()
        .collect();
        let joints: BTreeSet<String> = ["arm-a".to_owned(), "arm-b".to_owned()]
            .into_iter()
            .collect();
        let tracks = no_tracks();
        let clock = Clock::from(0.0);
        let pose_of = node_poses(&played, &joints, &tracks, clock);
        let palette = crate::skin::joint_matrices(&skin, &pose_of);
        let carried = Mat4::trs([5.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
        assert_matrix(&palette[0], &carried, "arm-a carried by the root");
        assert_matrix(&palette[1], &carried, "arm-b carried by the root");
    }
}
