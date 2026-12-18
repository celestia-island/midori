//! Official plugin: keyframed motion, driven by the scene's own clock.
//!
//! The plugin owns the scene node kind `anim.track`, declared in its
//! `akivili.plugin.toml` and interpreted straight from the scene document:
//!
//! ```toml
//! [[nodes]]
//! id = "left"
//! kind = "model.gltf"
//! [nodes.config]
//! asset = "cube.glb"
//!
//! [[nodes]]
//! id = "sway"
//! kind = "anim.track"
//! [nodes.config]
//! target = "left"          # the node whose position moves
//! axis = "x"               # which axis of it
//! keys = [[0.0, -1.5], [2.0, 1.5], [4.0, -1.5]]
//! interpolation = "smooth" # or "linear" (the default) / "discrete"
//! mode = "loop"            # or "once" / "ping-pong"
//! ```
//!
//! # What a track is
//!
//! A track moves **one axis of one node's position, rotation, or scale**, along
//! a curve through the keyframes `(time, value)`. The document
//! chooses scene seconds or frame numbers as that time, and how the curve reads
//! between two keys: `linear` (the default), `smooth` (three.js's
//! `InterpolateSmooth` cubic spline, ending rules and all — including the
//! first-round one a repeat has) or `discrete` (a step function). That is the
//! smallest thing that is honestly "animation": it has a curve, a clock and a
//! loop, and each of those can be measured.
//!
//! On top of that curve sit the other two halves of M1's "curves + blending +
//! fsm": a track may name a **`weight`** and a **`state`**, several tracks may
//! stack on one node by weight ([`blend`] is the weighting), and a [`Machine`]
//! names the states and the order they are entered in — [`Machine::weights_at`]
//! is the cross-fade between two of them. `scenes/anim/gait.toml` is a scene that
//! uses all three.
//!
//! (This paragraph used to say blending and the state machine were *not* here and
//! that M1 was one third done. That was true when it was written and stopped
//! being true when they landed; a delta review found the crate still describing
//! the earlier version.)
//!
//! # The clock
//!
//! The time a track is evaluated at is [`SceneClock`], a resource the
//! *application* owns: the windowed lane advances it by the frame's time, and a
//! still lane sets it to one instant, so that a picture of second three is the
//! picture of second three however long the renderer took to get there. It is
//! deliberately not `Time`: wall-clock time is the one thing a still cannot
//! reproduce.
//!
//! # Where the target comes from, and why the track goes below it
//!
//! The dispatcher mounts nodes in document order and gives every mounted entity
//! a [`SceneNodeRef`] carrying the document's id. A track looks its target up by
//! that id **when it is mounted**, so a track written *above* the node it moves
//! is refused by name ("write the track after the node it moves") rather than
//! silently doing nothing — a scene is a document, and the order in it is
//! readable.
//!
//! # Why the transform is written every frame
//!
//! The document says where a node stands; a track says where it stands at a
//! moment. The dispatcher sets the transform at mount and at every reconcile,
//! and this plugin's system sets it again each frame while the clock runs, so a
//! re-mounted scene, an edit through the tool surface and a moving node do not
//! fight: the mount is the position at rest, the track is the position in
//! motion, and the track wins for as long as it is running.

#![forbid(unsafe_code)]

use midori_scene::{MountError, SceneNode};
use serde::Deserialize;

/// Which axis of a node's transform a track moves.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Axis {
    /// Rightwards.
    #[default]
    X,
    /// Upwards.
    Y,
    /// Towards the viewer.
    Z,
}

/// Which part of the target's transform a track changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Property {
    /// Translation in world units.
    #[default]
    Position,
    /// Intrinsic x-y-z Euler rotation in radians.
    Rotation,
    /// Size along each local axis.
    Scale,
    /// The material's colour — three.js's `.material.color` track, written as
    /// a linear channel value (the axis names r/g/b).
    Tint,
    /// The material's opacity, 0..1 — three.js's `.material.opacity` track.
    /// Only the x axis is read; the value is the alpha itself.
    Opacity,
}

/// Which clock a track's keyframe times refer to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrackClock {
    /// Elapsed scene seconds, the normal choice for time-based motion.
    #[default]
    Scene,
    /// Rendered frame numbers, for frame-dependent reference animations.
    Frame,
}

/// How a track reads between two keys.
///
/// The names are three.js's own (`InterpolateLinear` / `InterpolateSmooth` /
/// `InterpolateDiscrete`), because a scene that says `smooth` has to mean what a
/// three.js clip means by it or the two engines draw different pictures from the
/// same document. `bezier` is deliberately absent: three.js's BezierInterpolant
/// reads per-key in/out tangents that a `[seconds, value]` key cannot carry, so
/// naming it here would be a promise the document format cannot keep.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Interpolation {
    /// A straight line between the two keys. The original behaviour.
    #[default]
    Linear,
    /// A cubic spline through the keys, with each key's tangent taken from the
    /// linear slope between its neighbours — three.js's `CubicInterpolant`.
    ///
    /// The ends follow three.js's `_setEndings` rule, including its first-round
    /// exception for [`Mode::Loop`]: a repeat starts with a flat start tangent
    /// and a wrapped end, and wraps at both ends only from the second round on
    /// (`Mode::endings` is the table).
    Smooth,
    /// Holds the previous key's value until the next one begins — a step
    /// function, three.js's `DiscreteInterpolant`.
    Discrete,
}

/// What a track does when the clock passes its last key.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Keeps its last value.
    #[default]
    Once,
    /// Starts again from the first key.
    Loop,
    /// Runs back to the first key and then forward again.
    PingPong,
}

/// How the spline behaves at the two ends of a track.
///
/// three.js picks these from the action's loop mode and its **round**
/// (`AnimationAction`'s `_setEndings`):
///
/// | mode | round | start | end |
/// |---|---|---|---|
/// | `once` | the only one | ZeroSlope | ZeroSlope |
/// | `loop` | the first | ZeroSlope | WrapAround |
/// | `loop` | every later one | WrapAround | WrapAround |
/// | `ping-pong` | every one | ZeroSlope | ZeroSlope |
///
/// The table covers forward playback (this repository has no reverse play) and
/// no finite `repetitions` (the document has no such field).
///
/// The first round of a repeat is the row that is easy to get wrong: the
/// library calls `_setEndings(true, repetitions === 0, …)` when the action
/// starts, and `repetitions` is `Infinity` for a repeat — so the start is
/// `ZeroSlopeEnding` (because `zeroSlopeAtStart` defaults to true) while the
/// end is already `WrapAroundEnding`; only when the clock wraps does
/// `_setEndings(false, false, …)` make both ends wrap. A scene whose keys are
/// symmetric cannot see the difference, which is exactly why it is written down
/// here and pinned by an asymmetric test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    /// three.js's `ZeroSlopeEnding`: the end tangent is flat.
    ZeroSlope,
    /// three.js's `WrapAroundEnding`: the curve borrows the other end's sample.
    WrapAround,
}

impl Mode {
    /// The ending pair three.js gives a track in this loop mode and round.
    ///
    /// `first_round` is false once the clock has passed the last key on a
    /// [`Mode::Loop`] track; every other mode ends the same way on every round.
    fn endings(self, first_round: bool) -> (Ending, Ending) {
        match self {
            // LoopOnce: `_setEndings(true, true, false)` with the default
            // `zeroSlopeAtStart`/`zeroSlopeAtEnd` both true.
            Mode::Once => (Ending::ZeroSlope, Ending::ZeroSlope),
            // LoopRepeat: the first round starts flat and ends wrapping
            // (`_setEndings(true, false, false)`); every later round wraps at
            // both ends (`_setEndings(false, false, false)`).
            Mode::Loop if first_round => (Ending::ZeroSlope, Ending::WrapAround),
            Mode::Loop => (Ending::WrapAround, Ending::WrapAround),
            // LoopPingPong: `_setEndings(…, pingPong = true)` — zero slope,
            // because the curve is meant to turn round at each end.
            Mode::PingPong => (Ending::ZeroSlope, Ending::ZeroSlope),
        }
    }
}

/// The configuration of an `anim.track`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackConfig {
    /// The node whose transform moves.
    pub target: String,
    /// Which part of its transform moves.
    #[serde(default)]
    pub property: Property,
    /// Which clock the keyframe times use.
    #[serde(default)]
    pub clock: TrackClock,
    /// Which axis of it.
    #[serde(default)]
    pub axis: Axis,
    /// How the curve reads between two of those keys.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// The keyframes, as `[seconds, value]` pairs, in time order.
    pub keys: Vec<[f64; 2]>,
    /// What happens after the last key.
    #[serde(default)]
    pub mode: Mode,
    /// How much this track counts when another track moves the same axis.
    ///
    /// Two tracks on one axis of one node are **blended**: the value is the
    /// weighted mean of what each says, so a node can be half walking and half
    /// running. A track with no weight is a track that always plays at full
    /// strength unless a state cross-fade says otherwise.
    #[serde(default = "unity")]
    pub weight: f64,
    /// The state of a machine this track only plays in.
    ///
    /// Without a state, a track plays whatever the machine is doing. With one,
    /// it plays while the machine is in that state — and during a cross-fade,
    /// partly, which is what makes the switch a blend rather than a snap.
    #[serde(default)]
    pub state: Option<String>,
}

/// The default weight: full strength.
fn unity() -> f64 {
    1.0
}

impl TrackConfig {
    /// Checks what the document can be wrong about, without looking at the
    /// world: keyframes, order, and a target that is not the track itself.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.keys.is_empty() {
            return Err(MountError::config(
                node,
                "`keys` needs at least one keyframe",
            ));
        }
        if self.keys.len() > 4_096 {
            return Err(MountError::config(
                node,
                format!(
                    "`keys` holds {} keyframes; a track carries at most 4096",
                    self.keys.len()
                ),
            ));
        }
        let mut previous = f64::NEG_INFINITY;
        for [when, value] in &self.keys {
            if !when.is_finite() || !value.is_finite() {
                return Err(MountError::config(
                    node,
                    "every keyframe has to be two finite numbers, `[seconds, value]`",
                ));
            }
            if *when < previous {
                return Err(MountError::config(
                    node,
                    format!("`keys` are out of order: {when} s comes after {previous} s"),
                ));
            }
            previous = *when;
        }
        if self.target.trim().is_empty() {
            return Err(MountError::config(
                node,
                "`target` names the node whose transform moves",
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(MountError::config(
                node,
                format!("`weight` is {0}, and a weight is zero or more", self.weight),
            ));
        }
        if let Some(state) = &self.state
            && state.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`state` names a state of the machine, and a state has a name",
            ));
        }
        if self.target == node.id {
            return Err(MountError::config(
                node,
                "a track cannot move itself: `target` names the node whose transform moves, not the track",
            ));
        }
        Ok(())
    }
}

/// The value a track holds at `t`, read with [`Interpolation::Linear`].
///
/// This is the original curve and what a document that names no
/// `interpolation` gets; it is a delegate rather than a second model, so the
/// clock handling and the end behaviour live in one place ([`at_time_with`]).
pub fn at_time(keys: &[[f64; 2]], mode: Mode, t: f64) -> f64 {
    at_time_with(keys, mode, Interpolation::Linear, t)
}

/// The value a track holds at `t`.
///
/// The clock is resolved first (flat before the first key, wrapping for
/// [`Mode::Loop`], folding for [`Mode::PingPong`]), and only then does the
/// [`Interpolation`] decide how the curve reads *between* two keys — so how a
/// track loops and how it eases are two answers and not one.
///
/// [`Interpolation::Smooth`] is three.js's `CubicInterpolant`, term for term:
/// the same Hermite weights, the same neighbour tangents taken from the linear
/// slope over each neighbour's interval, and the same ending rules — chosen,
/// as the library chooses them, from the loop mode **and the round** (a repeat
/// starts flat and wraps only from its second round on; the table is on
/// `Mode::endings`). The numbers in this module's tests are that library's own
/// output rather than this implementation's expectations.
///
/// Two places where this deliberately does NOT copy three.js's *player*:
///
/// - **A single-interval repeat.** `CubicInterpolant` recomputes its end
///   weights only when the interval changes, and a two-key track has one
///   interval for the whole run — so three.js's mixer keeps the first round's
///   `{ZeroSlope, WrapAround}` weights for ever and a `_setEndings(false, false,
///   …)` at the wrap never reaches the picture (measured: a two-key repeat
///   reads 0.361328125 at 2.25 s where its own settings say 0.83984375). The
///   answer here is what the settings say, because a decision that reads only
///   the clock is the one a still can reproduce; the quirk is three.js caching
///   an answer it already knows is stale.
/// - **The instant exactly on the last key.** This reads the last key's value
///   (the seam belongs to the cycle that just finished, which is this
///   repository's rule for every curve); three.js's mixer has already wrapped
///   and reads the first one. One instant per cycle.
///
/// Neither changes a frame of a first-round picture, which is what the still
/// lanes pin.
pub fn at_time_with(keys: &[[f64; 2]], mode: Mode, interpolation: Interpolation, t: f64) -> f64 {
    match keys {
        [] => 0.0,
        [only] => only[1],
        _ => {
            let first = keys[0][0];
            let last = keys[keys.len() - 1][0];
            let span = last - first;
            // A clock before the first key holds the first value.
            if t < first {
                return keys[0][1];
            }
            // Which round of a repeat the clock is in: the first one starts flat
            // at its beginning (three.js's `_setEndings(true, false, …)`) and
            // every later one wraps at both ends. Derived from the clock alone —
            // no state — because a still at `--at N` has to give the same
            // picture however many frames the renderer took to get there.
            //
            // The boundary belongs to the first round (t < last), but which way
            // it is written cannot be seen: at exactly last the wrap below pins
            // the sample time to the last key, where the interval's p is 1 and
            // the ending weights multiply to nothing. Kept strict so it reads
            // the way the sentence above does.
            let first_round = match mode {
                Mode::Loop => t < last,
                _ => true,
            };
            let when = if t >= last {
                match mode {
                    Mode::Once => return keys[keys.len() - 1][1],
                    Mode::Loop if span > 0.0 => {
                        // The seam belongs to the end of the cycle that just
                        // finished: at exactly one span the pose is the last
                        // key's, which is what `Once` shows there too, and
                        // what makes a loop whose ends match look continuous.
                        let into = (t - first) % span;
                        if into == 0.0 { last } else { first + into }
                    }
                    Mode::PingPong if span > 0.0 => {
                        // Fold the time into the span: forward on the way out,
                        // backward on the way home.
                        let folded = (t - first) % (2.0 * span);
                        first
                            + if folded > span {
                                2.0 * span - folded
                            } else {
                                folded
                            }
                    }
                    _ => return keys[keys.len() - 1][1],
                }
            } else {
                t
            };
            let when = when.clamp(first, last);
            // The segment this time falls in, by binary search: a track may
            // carry thousands of keys and this runs every frame.
            let mut low = 0usize;
            let mut high = keys.len() - 1;
            while high - low > 1 {
                let middle = (low + high) / 2;
                if keys[middle][0] <= when {
                    low = middle;
                } else {
                    high = middle;
                }
            }
            let (from, to) = (keys[low], keys[high]);
            let length = to[0] - from[0];
            if length <= 0.0 {
                // Two keys at the same instant: the later one wins, which is
                // the only reading that does not divide by zero.
                return to[1];
            }
            match interpolation {
                // three.js's DiscreteInterpolant: the value of the key that
                // preceded the interval, held until the next one begins. At
                // the track's own end that key IS the last one — the seam
                // belongs to the cycle that just finished (see the loop wrap
                // above), and a step function that fell back one key there
                // would show a one-frame platform nobody asked for.
                // A non-finite sample time (`at_time_with` is a public function
                // and its caller may hand one in) is not a position: every other
                // curve carries the NaN through, and this arm does too instead
                // of silently answering with the previous key.
                Interpolation::Discrete if when.is_nan() => f64::NAN,
                Interpolation::Discrete if when >= last => to[1],
                Interpolation::Discrete => from[1],
                Interpolation::Linear => {
                    let along = (when - from[0]) / length;
                    from[1] + (to[1] - from[1]) * along
                }
                Interpolation::Smooth => smooth_at(keys, mode, first_round, low, high, when),
            }
        }
    }
}

/// three.js's `CubicInterpolant` over the interval `[low, high]` at `when`.
///
/// The weights are the library's, verbatim, because a spline that differs by a
/// rounding step is a spline whose pictures differ by a pixel and whose board
/// goes red for the wrong reason. A degenerate neighbour (two keys at one
/// instant, so the neighbour's interval has length zero) has no slope to take a
/// tangent from: its weight is zero and it contributes nothing, which is what
/// keeps a document that repeats a timestamp from filling the scene with NaN.
fn smooth_at(
    keys: &[[f64; 2]],
    mode: Mode,
    first_round: bool,
    low: usize,
    high: usize,
    when: f64,
) -> f64 {
    let (ending_start, ending_end) = mode.endings(first_round);
    let t0 = keys[low][0];
    let t1 = keys[high][0];
    // A pair of keys at the very top of the f64 range makes `t1 - t0` itself
    // infinite, and every weight below would then be a division by it. There
    // is no slope to speak of at that scale, so the tangent is taken flat (an
    // end weight of zero) and the value still comes from the two keys through
    // `s_from` / `s_to` — the curve stays finite, which three.js's own division
    // does not (measured: NaN for the whole track).
    let half_dt = (t1 - t0) * 0.5;
    let half_dt = if half_dt.is_finite() { half_dt } else { 0.0 };
    // A neighbour's tangent is the linear slope over its own interval, halved
    // into the current interval's half-width — `halfDt / (t0 - tPrev)` in the
    // library. A zero-length neighbour interval has no slope and gets no vote.
    let neighbour = |index: usize, gap: f64| -> Option<(f64, f64)> {
        if gap > 0.0 && gap.is_finite() {
            Some((half_dt / gap, keys[index][1]))
        } else {
            None
        }
    };
    let (weight_prev, value_prev) = if low > 0 {
        neighbour(low - 1, keys[low][0] - keys[low - 1][0])
    } else {
        match ending_start {
            // f'(t0) = 0: the previous sample is the interval's own upper key,
            // which is what the library substitutes (`iPrev = i1`, `tPrev = t1`).
            Ending::ZeroSlope => Some((0.5, keys[high][1])),
            // The curve borrows the sample across the seam for its VALUE, and
            // the gap it divides by is the LAST interval's — the library's
            // `tPrev = t0 + pp[last-1] - pp[last]` cancels the current `t0`
            // out, so the weight is `halfDt / (last interval)` whatever
            // interval is being read (`CubicInterpolant::intervalChanged_`).
            Ending::WrapAround => {
                let last = keys.len() - 1;
                neighbour(last - 1, keys[last][0] - keys[last - 1][0])
            }
        }
    }
    .unwrap_or((0.0, 0.0));
    let (weight_next, value_next) = if high + 1 < keys.len() {
        neighbour(high + 1, keys[high + 1][0] - keys[high][0])
    } else {
        match ending_end {
            Ending::ZeroSlope => Some((0.5, keys[high][1])),
            // `tNext = t1 + pp[1] - pp[0]` again cancels the current `t1`,
            // leaving the FIRST interval's length as the divisor.
            Ending::WrapAround => neighbour(1, keys[1][0] - keys[0][0]),
        }
    }
    .unwrap_or((0.0, 0.0));
    let p = (when - t0) / (t1 - t0);
    let p2 = p * p;
    let p3 = p2 * p;
    let s_prev = -weight_prev * p3 + 2.0 * weight_prev * p2 - weight_prev * p;
    let s_from =
        (1.0 + weight_prev) * p3 + (-1.5 - 2.0 * weight_prev) * p2 + (-0.5 + weight_prev) * p + 1.0;
    let s_to = (-1.0 - weight_next) * p3 + (1.5 + weight_next) * p2 + 0.5 * p;
    let s_next = weight_next * p3 - weight_next * p2;
    s_prev * value_prev + s_from * keys[low][1] + s_to * keys[high][1] + s_next * value_next
}

/// The configuration of an `anim.fsm`: a timeline of states, and how long the
/// switch between two of them takes.
///
/// ```toml
/// [[nodes]]
/// id = "gait"
/// kind = "anim.fsm"
/// [nodes.config]
/// fade = 0.5
/// keys = [["walk", 0.0], ["run", 2.0], ["walk", 4.0]]
/// ```
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MachineConfig {
    /// The states, as `[name, seconds]` pairs, in time order.
    pub keys: Vec<(String, f64)>,
    /// Seconds a switch takes. Zero means it snaps.
    #[serde(default)]
    pub fade: f64,
}

impl MachineConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.keys.is_empty() {
            return Err(MountError::config(node, "`keys` needs at least one state"));
        }
        if self.keys.len() > 1_024 {
            return Err(MountError::config(
                node,
                format!(
                    "`keys` holds {} states; a machine carries at most 1024",
                    self.keys.len()
                ),
            ));
        }
        if !self.fade.is_finite() || self.fade < 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`fade` is {0}, and a fade is zero or more seconds",
                    self.fade
                ),
            ));
        }
        let mut previous = f64::NEG_INFINITY;
        for (name, when) in &self.keys {
            if name.trim().is_empty() {
                return Err(MountError::config(node, "every state needs a name"));
            }
            if !when.is_finite() || *when < previous {
                return Err(MountError::config(
                    node,
                    format!("`keys` are out of order at `{name}` ({when} s)"),
                ));
            }
            previous = *when;
        }
        Ok(())
    }
}

/// What a mounted machine knows: its states, when each begins, and how long a
/// switch takes.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "bevy", derive(bevy::ecs::component::Component))]
pub struct Machine {
    /// The states, `(name, when it begins)`.
    pub keys: Vec<(String, f64)>,
    /// Seconds a switch takes.
    pub fade: f64,
}

impl Machine {
    /// The weight of every state at `t`: one state at full strength, two of
    /// them part-way through a fade, and the sum always one.
    ///
    /// A fade is a straight line from the state that was playing to the one
    /// that is starting; before the first key the first state is playing, and
    /// a machine with no fade is a machine that snaps.
    pub fn weights_at(&self, t: f64) -> std::collections::BTreeMap<String, f32> {
        let mut weights = std::collections::BTreeMap::new();
        let Some(first) = self.keys.first() else {
            return weights;
        };
        // Which key is playing: the last one that has begun.
        let mut playing = 0usize;
        for (index, (_, when)) in self.keys.iter().enumerate() {
            if *when <= t {
                playing = index;
            }
        }
        let (name, began) = &self.keys[playing];
        // A fade may not outlast the state it fades into: if `fade` is longer than
        // the gap to the next key, the transition is cut in half when that key
        // begins and the weight jumps from about a half to one — measured by a
        // delta review as a 144-pixel jump in one frame of the real binary
        // (`fade = 2.0` over keys at 0/1/2 s: 0.495 -> 1.000 at t = 2.0).
        let span = self
            .keys
            .get(playing + 1)
            .map(|(_, next)| (next - began).max(0.0))
            .unwrap_or(f64::INFINITY);
        let fade = self.fade.min(span);
        let fading = playing > 0 && fade > 0.0 && t < began + fade;
        if fading {
            let along = ((t - began) / fade).clamp(0.0, 1.0) as f32;
            let previous = &self.keys[playing - 1].0;
            // Consecutive keys MAY share a name (check enforces only order
            // and non-empty names). `insert` would overwrite the first entry,
            // losing half the cross-fade weight for the entire fade window
            // (measured: weights_at(2.5) = {"walk": 0.5}, sum 0.5). Accumulate
            // instead: the doc comment promises "the sum always one".
            *weights.entry(previous.clone()).or_insert(0.0) += 1.0 - along;
            *weights.entry(name.clone()).or_insert(0.0) += along;
        } else {
            weights.insert(name.clone(), 1.0);
        }
        let _ = first;
        weights
    }

    /// The state playing at `t`, which is the one at full strength.
    pub fn state_at(&self, t: f64) -> Option<&str> {
        self.weights_at(t)
            .into_iter()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(name, _)| {
                self.keys
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(n, _)| n.as_str())
                    .unwrap_or("")
            })
            .filter(|name| !name.is_empty())
    }
}

/// The blend a frame's tracks make of one axis of one node.
///
/// Two tracks on one axis are a weighted mean, not a fight for the last write:
/// the value is `sum(weight * value) / sum(weight)`, so a node can be part-way
/// between two poses — which is the whole of what "blending" means here. A
/// track whose state is not playing contributes nothing; a total weight of zero
/// is not a value at zero, it is no answer at all, and the axis is left where it
/// was rather than snapped to the origin.
pub fn blend(contributions: &[(f64, f64)]) -> Option<f64> {
    let total: f64 = contributions.iter().map(|(_, weight)| *weight).sum();
    if contributions.is_empty() || !total.is_finite() || total <= 0.0 {
        return None;
    }
    // Weights are **normalized before multiplying**: `value * weight` overflows
    // to `inf` when both are huge, even though the answer is ordinary — the
    // m23 harness measured `blend([(3, 8.9e307), (5, 8.9e307)])` as `Some(inf)`
    // (right answer: 4). Dividing first keeps every product in range, and the
    // result is the same weighted mean by construction.
    let blended: f64 = contributions
        .iter()
        .map(|(value, weight)| value * (weight / total))
        .sum::<f64>();
    if !blended.is_finite() {
        return None;
    }
    Some(blended)
}

/// What a mounted track knows: which entity it moves, on which axis, and its
/// keys.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "bevy", derive(bevy::ecs::component::Component))]
pub struct Track {
    /// The node whose transform moves, named by the document.
    pub target: String,
    /// Which part of its transform moves.
    pub property: Property,
    /// Which clock its keyframe times use.
    pub clock: TrackClock,
    /// Which axis.
    pub axis: Axis,
    /// How the curve reads between two keys.
    pub interpolation: Interpolation,
    /// The keyframes.
    pub keys: Vec<[f64; 2]>,
    /// What happens after the last one.
    pub mode: Mode,
    /// How much this track counts when another moves the same axis.
    pub weight: f64,
    /// The state it only plays in, when it has one.
    pub state: Option<String>,
}

/// The configuration of an `anim.vector`: three axes on one clock.
///
/// three.js calls this a `VectorKeyframeTrack` — one time list and a value list
/// three wide. The document shape here is the same flat list, because a scene
/// is a document read by people:
///
/// ```toml
/// [[nodes]]
/// id = "sweep"
/// kind = "anim.vector"
/// [nodes.config]
/// target = "probe"
/// property = "position"
/// interpolation = "smooth"
/// keys = [[0.0, -1.5, 0.0, 0.0], [2.0, 1.5, 1.0, 0.0]]
/// ```
///
/// # Why this is a separate kind and not a wider `anim.track`
///
/// A vector track writes **all three axes in one weight**. Two `anim.track`s on
/// x and y are two independent weights: split the axes into scalars and each can
/// be weighted on its own, which is a pose nobody asked for. One track holds
/// them together. (`blend` normalises, so a lone vector at weight 0.5 reads its
/// keys' full value — the weight is a share of the mix, not a scale on the
/// pose; what the type guarantees is that the three axes take the same share.)
/// three.js's own reason for the type is the same: one track, one interpolant,
/// three samples per key.
///
/// A scalar `anim.track` and a vector `anim.vector` on the same node and
/// property are refused at mount, because there is no reading of "the x axis
/// says 1 and the vector says 2" that is not a coin toss.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VectorConfig {
    /// The node whose transform moves.
    pub target: String,
    /// Which part of its transform moves.
    #[serde(default)]
    pub property: Property,
    /// Which clock the keyframe times use.
    #[serde(default)]
    pub clock: TrackClock,
    /// How the curve reads between two of those keys.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// The keyframes, as `[seconds, x, y, z]`, in time order.
    pub keys: Vec<[f64; 4]>,
    /// What happens after the last key.
    #[serde(default)]
    pub mode: Mode,
    /// How much this track counts when another moves the same node.
    #[serde(default = "unity")]
    pub weight: f64,
    /// The state of a machine this track only plays in.
    #[serde(default)]
    pub state: Option<String>,
}

impl VectorConfig {
    /// Checks what the document can be wrong about, without looking at the
    /// world: keyframes, order, and a target that is not the track itself.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.keys.is_empty() {
            return Err(MountError::config(
                node,
                "`keys` needs at least one keyframe",
            ));
        }
        if self.keys.len() > 4_096 {
            return Err(MountError::config(
                node,
                format!(
                    "`keys` holds {} keyframes; a track carries at most 4096",
                    self.keys.len()
                ),
            ));
        }
        let mut previous = f64::NEG_INFINITY;
        for key in &self.keys {
            let (when, value) = (key[0], &key[1..]);
            if !when.is_finite() || value.iter().any(|part| !part.is_finite()) {
                return Err(MountError::config(
                    node,
                    "every keyframe has to be a finite time and three finite numbers, `[seconds, x, y, z]`",
                ));
            }
            if when < previous {
                return Err(MountError::config(
                    node,
                    format!("`keys` are out of order: {when} s comes after {previous} s"),
                ));
            }
            previous = when;
        }
        if self.target.trim().is_empty() {
            return Err(MountError::config(
                node,
                "`target` names the node whose transform moves",
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(MountError::config(
                node,
                format!("`weight` is {0}, and a weight is zero or more", self.weight),
            ));
        }
        if let Some(state) = &self.state
            && state.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`state` names a state of the machine, and a state has a name",
            ));
        }
        if self.target == node.id {
            return Err(MountError::config(
                node,
                "a track cannot move itself: `target` names the node whose transform moves, not the track",
            ));
        }
        Ok(())
    }
}

/// A quaternion as a document writes it: `[x, y, z, w]`, the same order
/// three.js's `QuaternionKeyframeTrack` takes.
pub type Quaternion = [f64; 4];

/// The quaternion a flat `[seconds, x, y, z, w]` key carries.
///
/// The document shape is flat — `[t, x, y, z]` for a vector, `[t, x, y, z, w]`
/// for a rotation — so a scene writes one list per keyframe rather than a
/// nested one. The readers of the curve still want the quaternion on its own;
/// this is that, without copying the time.
pub fn quaternion_of(key: &[f64; 5]) -> Quaternion {
    [key[1], key[2], key[3], key[4]]
}

/// The configuration of an `anim.rotation`: keyframed orientation.
///
/// three.js calls this a `QuaternionKeyframeTrack`, and two of its rules are
/// not the ones a position track follows:
///
/// - **Between two keys it slerps**, not lerps. A straight line through two
///   quaternions is not a rotation between them, and `blend`-style component
///   means would shorten the quaternion and change the angle the picture shows.
/// - **`smooth` falls back to `linear`** — three.js prints
///   `unsupported interpolation for quaternion keyframe track` and uses the
///   default. Here the document is refused instead, because a scene that asked
///   for a spline and silently got slerp is a scene whose author will not find
///   out until the picture disagrees with what they wrote.
///
/// The keys are `[seconds, x, y, z, w]`. They are normalised when the track
/// is mounted, so a document may write an unnormalised rotation and get the
/// same picture as one that spent the time to normalise it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotationConfig {
    /// The node whose orientation turns.
    pub target: String,
    /// Which clock the keyframe times use.
    #[serde(default)]
    pub clock: TrackClock,
    /// How the orientation is read between two keys.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// The keyframes, as `[seconds, x, y, z, w]`, in time order.
    pub keys: Vec<[f64; 5]>,
    /// What happens after the last key.
    #[serde(default)]
    pub mode: Mode,
    /// How much this track counts when another turns the same node.
    #[serde(default = "unity")]
    pub weight: f64,
    /// The state of a machine this track only plays in.
    #[serde(default)]
    pub state: Option<String>,
}

impl RotationConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.keys.is_empty() {
            return Err(MountError::config(
                node,
                "`keys` needs at least one keyframe",
            ));
        }
        if self.keys.len() > 4_096 {
            return Err(MountError::config(
                node,
                format!(
                    "`keys` holds {} keyframes; a track carries at most 4096",
                    self.keys.len()
                ),
            ));
        }
        let mut previous = f64::NEG_INFINITY;
        for key in &self.keys {
            let (when, value) = (key[0], &key[1..]);
            if !when.is_finite() || value.iter().any(|part| !part.is_finite()) {
                return Err(MountError::config(
                    node,
                    "every keyframe has to be a finite time and four finite numbers, `[seconds, x, y, z, w]`",
                ));
            }
            // A zero quaternion has no orientation: normalising it divides by
            // zero, and slerping from it lands nowhere. Refused by name.
            let length = value.iter().map(|part| part * part).sum::<f64>().sqrt();
            if length <= 0.0 {
                return Err(MountError::config(
                    node,
                    "a keyframe's rotation is all zeros, and a zero quaternion has no orientation",
                ));
            }
            if when < previous {
                return Err(MountError::config(
                    node,
                    format!("`keys` are out of order: {when} s comes after {previous} s"),
                ));
            }
            previous = when;
        }
        if self.target.trim().is_empty() {
            return Err(MountError::config(
                node,
                "`target` names the node whose orientation turns",
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(MountError::config(
                node,
                format!("`weight` is {0}, and a weight is zero or more", self.weight),
            ));
        }
        if let Some(state) = &self.state
            && state.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`state` names a state of the machine, and a state has a name",
            ));
        }
        if self.target == node.id {
            return Err(MountError::config(
                node,
                "a track cannot turn itself: `target` names the node whose orientation turns, not the track",
            ));
        }
        // three.js warns and falls back to linear here; a document that asked
        // for a spline and got slerp would keep its author guessing.
        if self.interpolation == Interpolation::Smooth {
            return Err(MountError::config(
                node,
                "a rotation track cannot be `smooth`: three.js warns `unsupported interpolation for quaternion keyframe track` for a smooth quaternion track and silently uses slerp, so write `linear` (slerp) or `discrete` instead of asking for a spline you would not get",
            ));
        }
        Ok(())
    }
}
/// What a mounted vector track knows: which entity it moves, which property, and
/// its three-wide keys.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "bevy", derive(bevy::ecs::component::Component))]
pub struct VectorTrack {
    /// The node whose transform moves, named by the document.
    pub target: String,
    /// Which part of its transform moves.
    pub property: Property,
    /// Which clock its keyframe times use.
    pub clock: TrackClock,
    /// How the curve reads between two keys.
    pub interpolation: Interpolation,
    /// The keyframes, as `[seconds, x, y, z]`.
    pub keys: Vec<[f64; 4]>,
    /// What happens after the last one.
    pub mode: Mode,
    /// How much this track counts when another moves the same node.
    pub weight: f64,
    /// The state it only plays in, when it has one.
    pub state: Option<String>,
}

impl VectorTrack {
    /// The triple this track holds at `t`.
    ///
    /// Each axis is read through the same curve a scalar `anim.track` uses —
    /// literally the same function, so the first-round ending rule, the seam,
    /// the step function and the NaN behaviour are the ones already pinned by
    /// the scalar tests rather than a second implementation that would have to
    /// be kept in step. three.js does the same thing one level down: a
    /// `VectorKeyframeTrack` runs one `CubicInterpolant` with a sample size of
    /// three, which is exactly three scalar curves sharing one time list.
    pub fn value_at(&self, t: f64) -> [f64; 3] {
        let axis = |index: usize| {
            let scalar: Vec<[f64; 2]> = self
                .keys
                .iter()
                .map(|key| [key[0], key[1 + index]])
                .collect();
            at_time_with(&scalar, self.mode, self.interpolation, t)
        };
        [axis(0), axis(1), axis(2)]
    }
}

/// What a mounted rotation track knows: which entity it turns, and its keys.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "bevy", derive(bevy::ecs::component::Component))]
pub struct RotationTrack {
    /// The node whose orientation turns, named by the document.
    pub target: String,
    /// Which clock its keyframe times use.
    pub clock: TrackClock,
    /// How the orientation is read between two keys (slerp or step).
    pub interpolation: Interpolation,
    /// The keyframes, normalised at mount.
    pub keys: Vec<[f64; 5]>,
    /// What happens after the last one.
    pub mode: Mode,
    /// How much this track counts when another turns the same node.
    pub weight: f64,
    /// The state it only plays in, when it has one.
    pub state: Option<String>,
}

impl RotationTrack {
    /// The orientation this track holds at `t`.
    ///
    /// The clock is resolved first, exactly as the scalar and vector tracks
    /// resolve it (`at_time_with`'s own wrap, fold and seam rules), and the
    /// span between the two keys that bracket the clock is then slerped. The
    /// slerp itself is three.js's `Quaternion.slerpFlat`: the shorter arc
    /// (`dot < 0` flips the second key), true spherical interpolation while
    /// the angle is large enough to divide by its sine (`dot < 0.9995`), and a
    /// normalised lerp above it, where `sin(theta)` is too small to trust.
    pub fn value_at(&self, t: f64) -> Quaternion {
        match self.keys.len() {
            0 => [0.0, 0.0, 0.0, 1.0],
            1 => quaternion_of(&self.keys[0]),
            _ => {
                let first = self.keys[0][0];
                let last = self.keys[self.keys.len() - 1][0];
                let span = last - first;
                if t < first {
                    return quaternion_of(&self.keys[0]);
                }
                // The clock resolution is the scalar track's, so a rotation
                // repeats, folds and lands on the same seam instant as every
                // other kind. `before` and `after` are the bracketing keys.
                let when = if t >= last {
                    match self.mode {
                        Mode::Once => return quaternion_of(&self.keys[self.keys.len() - 1]),
                        Mode::Loop if span > 0.0 => {
                            let into = (t - first) % span;
                            if into == 0.0 { last } else { first + into }
                        }
                        Mode::PingPong if span > 0.0 => {
                            let folded = (t - first) % (2.0 * span);
                            first
                                + if folded > span {
                                    2.0 * span - folded
                                } else {
                                    folded
                                }
                        }
                        _ => return quaternion_of(&self.keys[self.keys.len() - 1]),
                    }
                } else {
                    t
                };
                let when = when.clamp(first, last);
                let mut low = 0usize;
                let mut high = self.keys.len() - 1;
                while high - low > 1 {
                    let middle = (low + high) / 2;
                    if self.keys[middle][0] <= when {
                        low = middle;
                    } else {
                        high = middle;
                    }
                }
                let (t0, q0) = (self.keys[low][0], quaternion_of(&self.keys[low]));
                let (t1, q1) = (self.keys[high][0], quaternion_of(&self.keys[high]));
                let length = t1 - t0;
                if length <= 0.0 || when.is_nan() {
                    // Two keys at one instant: the later one wins, as in the
                    // scalar kind. A clock that is not a number is a different
                    // answer here — the scalar kind returns NaN and the caller
                    // sees a number that is not one, while an orientation has
                    // to be a unit quaternion or the node's transform is
                    // poisoned for the rest of the run. The bracketing key is
                    // the closest thing to an answer there is.
                    return q1;
                }
                match self.interpolation {
                    Interpolation::Discrete => {
                        // The key that preceded the interval, as in the scalar
                        // kind, with the same seam rule: at the track's own end
                        // the seam belongs to the cycle that just finished, so
                        // the last key is the answer.
                        if when >= last { q1 } else { q0 }
                    }
                    // `smooth` is refused at mount for this kind, so only slerp
                    // reaches here along with the fallback.
                    _ => slerp(q0, q1, (when - t0) / length),
                }
            }
        }
    }
}

/// three.js's `Quaternion.slerpFlat`, as a value-returning function.
///
/// Kept term for term: the `dot < 0` flip takes the shorter arc (a rotation
/// from `q` to `-q` is the same rotation, but the long way round is a
/// different animation), and above `0.9995` — the small-angle side — the sine
/// of the angle is small enough that `sin(t*theta)/sin(theta)` loses its
/// precision, so the library lerps and renormalises instead. (The branch is
/// `if dot < 0.9995 { slerp } else { lerp }`: the threshold guards the small
/// side, not the large one.) It is not a taste call: it is where the two
/// formulas stop agreeing to float precision.
pub fn slerp(a: Quaternion, b: Quaternion, t: f64) -> Quaternion {
    let mut b = b;
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        dot = -dot;
    }
    let (mut s, mut along) = (1.0 - t, t);
    if dot < 0.9995 {
        let theta = dot.clamp(-1.0, 1.0).acos();
        let sin = theta.sin();
        s = (s * theta).sin() / sin;
        along = (t * theta).sin() / sin;
        [
            a[0] * s + b[0] * along,
            a[1] * s + b[1] * along,
            a[2] * s + b[2] * along,
            a[3] * s + b[3] * along,
        ]
    } else {
        let out = [
            a[0] * s + b[0] * along,
            a[1] * s + b[1] * along,
            a[2] * s + b[2] * along,
            a[3] * s + b[3] * along,
        ];
        normalise(out)
    }
}

/// A quaternion scaled to unit length, falling back to the identity when the
/// input has no length to scale.
///
/// The length is taken by first dividing through by the largest component, so
/// a document that writes components near the top of the f64 range cannot make
/// the squares overflow: `q*q` is infinite for `1e200` and the raw length check
/// would then quietly answer the identity, silently turning a 180-degree
/// orientation into no rotation at all (measured: `[1e200, 0, 0, 0]` — a real
/// document can write it, all four components finite).
pub fn normalise(q: Quaternion) -> Quaternion {
    let biggest = q.iter().fold(0.0f64, |seen, part| seen.max(part.abs()));
    if biggest <= 0.0 || !biggest.is_finite() {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let scaled = [
        q[0] / biggest,
        q[1] / biggest,
        q[2] / biggest,
        q[3] / biggest,
    ];
    let length = (scaled[0] * scaled[0]
        + scaled[1] * scaled[1]
        + scaled[2] * scaled[2]
        + scaled[3] * scaled[3])
        .sqrt();
    if length > 0.0 && length.is_finite() {
        [
            scaled[0] / length,
            scaled[1] / length,
            scaled[2] / length,
            scaled[3] / length,
        ]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// The orientation several rotation tracks make together, by slerping one
/// after another.
///
/// three.js's `PropertyMixer` does the same thing in its quaternion buffer:
/// the first contribution is taken whole and each later one is slerped in by
/// `weight / accumulated_weight`. Component-wise averaging would shorten the
/// quaternion and turn the picture by an angle nobody asked for, which is the
/// whole reason a rotation is not a vector.
pub fn blend_rotations(contributions: &[(Quaternion, f64)]) -> Option<Quaternion> {
    // The same overflow guard `blend` carries (`lib.rs`'s m23 note): two weights
    // at the top of the f64 range make `total` infinite, and `weight / inf` is
    // zero — the second contribution would be silently dropped and the mix
    // would come out as the first one. `blend` answers None there rather than a
    // wrong number, and this has to agree with it or two kinds of track would
    // treat the same weights differently.
    let mut total = 0.0;
    let mut out: Option<Quaternion> = None;
    for (q, weight) in contributions {
        if !weight.is_finite() || *weight <= 0.0 {
            continue;
        }
        // Weights are normalised before use, as `blend` does: `q * weight` is
        // not taken anywhere here, but `mix = weight / total` is the same
        // arithmetic and the same hazard.
        let scaled = *weight;
        if (total + scaled).is_infinite() {
            return None;
        }
        total += scaled;
        let mix = weight / total;
        out = Some(match out {
            None => *q,
            Some(current) => slerp(current, *q, mix),
        });
    }
    out.map(normalise)
}
/// The configuration of an `anim.morph`: the weights of a model's morph
/// targets, keyframed.
///
/// three.js calls this a `NumberKeyframeTrack` driving
/// `mesh.morphTargetInfluences`: one number per target, each 0..1, where the
/// pose is the base shape plus each target's offset scaled by its weight.
///
/// ```toml
/// [[nodes]]
/// id = "grow"
/// kind = "anim.morph"
/// [nodes.config]
/// target = "shape"
/// target_name = "tall"
/// keys = [[0.0, 0.0], [1.0, 1.0]]
/// ```
///
/// The weight is written into the `MorphWeights` component bevy_gltf puts on
/// the mesh's entity, which is a DESCENDANT of the model node — the same
/// subtree the animation player lives in (see `model` plugin's
/// `play_model_animations`, which found that the hard way).
///
/// `target_name` names the morph target; `index` is the fallback for a file
/// whose targets have no names. Naming is what a document should do: an index
/// is a position in a list the file's author can reorder.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MorphConfig {
    /// The model node whose morph targets move.
    pub target: String,
    /// The morph target's name in the glTF (its `extras.targetNames` entry).
    #[serde(default)]
    pub target_name: Option<String>,
    /// Which target to drive, by position, when the file gives no names.
    #[serde(default)]
    pub index: Option<usize>,
    /// Which clock the keyframe times use.
    #[serde(default)]
    pub clock: TrackClock,
    /// How the weight is read between two keys.
    #[serde(default)]
    pub interpolation: Interpolation,
    /// The keyframes: `[seconds, weight]`, in time order.
    pub keys: Vec<[f64; 2]>,
    /// What happens after the last key.
    #[serde(default)]
    pub mode: Mode,
    /// How much this track counts beside another driving the same target.
    #[serde(default = "unity")]
    pub weight: f64,
    /// The state of a machine this track only plays in.
    #[serde(default)]
    pub state: Option<String>,
}

impl MorphConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.keys.is_empty() {
            return Err(MountError::config(
                node,
                "`keys` needs at least one keyframe",
            ));
        }
        if self.keys.len() > 4_096 {
            return Err(MountError::config(
                node,
                format!(
                    "`keys` holds {} keyframes; a track carries at most 4096",
                    self.keys.len()
                ),
            ));
        }
        let mut previous = f64::NEG_INFINITY;
        for [when, value] in &self.keys {
            if !when.is_finite() || !value.is_finite() {
                return Err(MountError::config(
                    node,
                    "every keyframe has to be a finite time and a finite weight, `[seconds, weight]`",
                ));
            }
            if *when < previous {
                return Err(MountError::config(
                    node,
                    format!("`keys` are out of order: {when} s comes after {previous} s"),
                ));
            }
            previous = *when;
        }
        if self.target.trim().is_empty() {
            return Err(MountError::config(
                node,
                "`target` names the model whose morph targets move",
            ));
        }
        if self.target == node.id {
            return Err(MountError::config(
                node,
                "a track cannot drive itself: `target` names the model whose morph targets move, not the track",
            ));
        }
        // One target per track: a track that named both would be two answers
        // for "which target does this key drive".
        if self.target_name.is_some() && self.index.is_some() {
            return Err(MountError::config(
                node,
                "a track drives one target: write `target_name` or `index`, not both",
            ));
        }
        if self.target_name.is_none() && self.index.is_none() {
            return Err(MountError::config(
                node,
                "a track has to say which target it drives: write `target_name` (the glTF's own name) or `index`",
            ));
        }
        if let Some(name) = &self.target_name
            && name.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`target_name` names a morph target, and a name has letters",
            ));
        }
        if !self.weight.is_finite() || self.weight < 0.0 {
            return Err(MountError::config(
                node,
                format!("`weight` is {0}, and a weight is zero or more", self.weight),
            ));
        }
        if let Some(state) = &self.state
            && state.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`state` names a state of the machine, and a state has a name",
            ));
        }
        // A morph weight is a share of the target (0..=1 in glTF); a key
        // outside that is a document bug the loader would clamp silently.
        for [when, value] in &self.keys {
            if !(0.0..=1.0).contains(value) {
                return Err(MountError::config(
                    node,
                    format!(
                        "keyframed weight at {when} s is {value}, and a morph weight is from 0 to 1"
                    ),
                ));
            }
        }
        Ok(())
    }
}

/// What a mounted morph track knows.
#[derive(Debug, Clone, PartialEq)]
#[cfg_attr(feature = "bevy", derive(bevy::ecs::component::Component))]
pub struct MorphTrack {
    /// The model node whose morph targets move.
    pub target: String,
    /// The target's name, when the document named one.
    pub target_name: Option<String>,
    /// Its position in the mesh's list, when the document gave one.
    pub index: Option<usize>,
    /// Which clock its keyframe times use.
    pub clock: TrackClock,
    /// How the weight is read between two keys.
    pub interpolation: Interpolation,
    /// The keyframes.
    pub keys: Vec<[f64; 2]>,
    /// What happens after the last one.
    pub mode: Mode,
    /// How much this track counts beside another on the same target.
    pub weight: f64,
    /// The state it only plays in, when it has one.
    pub state: Option<String>,
}

impl MorphTrack {
    /// The weight this track holds at `t`, read through the scalar curve.
    ///
    /// Literally the same function an `anim.track` uses, so the first-round
    /// ending rule, the seam, the step function and the NaN behaviour are the
    /// ones already pinned rather than a second implementation.
    pub fn value_at(&self, t: f64) -> f64 {
        at_time_with(&self.keys, self.mode, self.interpolation, t)
    }
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    /// The three keys the rotation tests below use: the identity, a quarter
    /// turn about Y, and a 45-degree turn about X — three.js's own `q0`, `q1`,
    /// `q2` from `new Quaternion().setFromEuler(...)`.
    ///
    /// A quarter turn's components are `sin(45°)` and `cos(45°)`, which is
    /// `FRAC_1_SQRT_2`; the library prints 0.7071068 because that is the same
    /// number to seven places.
    fn rotation_keys() -> Vec<[f64; 5]> {
        vec![
            [0.0, 0.0, 0.0, 0.0, 1.0],
            [
                1.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            [3.0, 0.382_683_43, 0.0, 0.0, 0.923_879_53],
        ]
    }

    #[test]
    fn a_fade_longer_than_the_gap_is_cut_to_the_gap_rather_than_jumping() {
        // `fade = 2.0` over keys at 0/1/2 s: without the clamp the transition into
        // "walk" is cut in half when the second key begins, and the weight jumps
        // from 0.495 to 1.000 in one step — a 144-pixel jump in one frame of the
        // real binary (measured by a delta review).
        let machine = Machine {
            keys: vec![
                ("idle".to_owned(), 0.0),
                ("walk".to_owned(), 1.0),
                ("run".to_owned(), 2.0),
            ],
            fade: 2.0,
        };
        // Sweep the whole timeline in small steps: no weight may move by more
        // than a step's worth between neighbours.
        let step = 0.001;
        let mut previous = machine.weights_at(0.0);
        let mut worst: f32 = 0.0;
        let mut at_worst = 0.0;
        let mut t = step;
        while t <= 3.0 {
            let now = machine.weights_at(t);
            for (name, weight) in &now {
                let before = previous.get(name).copied().unwrap_or(0.0);
                let jump = (weight - before).abs();
                if jump > worst {
                    worst = jump;
                    at_worst = t;
                }
            }
            // A state that vanished is a jump to zero.
            for (name, before) in &previous {
                if !now.contains_key(name) && *before > worst {
                    worst = *before;
                    at_worst = t;
                }
            }
            previous = now;
            t += step;
        }
        // One step of a fade that lasts a second moves a thousandth; a cut in
        // half moves a half. A tenth is far above the former and far below the
        // latter.
        assert!(
            worst < 0.1,
            "the weight jumped by {worst} at {at_worst} s: a fade must be cut to the gap, \
             not snapped when the next key begins"
        );
        // And the fade still happens: at the middle of the first gap the state is
        // shared between the two names.
        // And the fade still happens — it finishes exactly when the next key
        // begins, which is why there is no jump: the state has all the weight
        // just before the hand-over.
        let shared = machine.weights_at(1.5);
        assert_eq!(
            shared.len(),
            2,
            "mid-fade the two states share it: {shared:?}"
        );
        let nearly = machine.weights_at(1.999);
        assert!(
            nearly.get("walk").copied().unwrap_or(0.0) > 0.99,
            "just before the next key the state holds the weight: {nearly:?}"
        );
    }

    #[test]
    fn two_keys_naming_the_same_state_keep_the_whole_cross_fade() {
        // `weights_at` cross-fades by adding `previous -> 1-along` and
        // `current -> along` to a map. When consecutive keys share a name the
        // two entries are the same entry, and writing it twice **replaces**
        // rather than adds: the field plays at half strength for the whole fade.
        // That was a real bug, fixed by accumulating — and a delta review found
        // the fix had no test of its own (reverting it to `insert` survived every
        // mutation), so it could regress silently.
        let machine = Machine {
            keys: vec![("walk".to_owned(), 0.0), ("walk".to_owned(), 2.0)],
            fade: 1.0,
        };
        for at in [1.5, 2.0, 2.5, 2.9] {
            let weights = machine.weights_at(at);
            let total: f32 = weights.values().sum();
            assert!(
                (total - 1.0).abs() < 1e-6,
                "at {at} s the weights are {weights:?}, and they must sum to one"
            );
            assert_eq!(weights.len(), 1, "the same state is one entry: {weights:?}");
            assert!(
                (weights["walk"] - 1.0).abs() < 1e-6,
                "at {at} s the state holds all of it: {weights:?}"
            );
        }
    }

    /// One function's own text: from its signature to the brace that closes its
    /// body, counted rather than searched for.

    #[test]
    fn a_curve_is_linear_between_its_keys_and_flat_past_its_ends() {
        let keys = [[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]];
        assert_eq!(
            at_time(&keys, Mode::Once, -5.0),
            0.0,
            "before the first key"
        );
        assert_eq!(at_time(&keys, Mode::Once, 0.0), 0.0);
        assert_eq!(at_time(&keys, Mode::Once, 0.5), 5.0);
        assert_eq!(at_time(&keys, Mode::Once, 1.0), 10.0);
        assert_eq!(at_time(&keys, Mode::Once, 2.0), 15.0);
        assert_eq!(at_time(&keys, Mode::Once, 3.0), 20.0);
        assert_eq!(
            at_time(&keys, Mode::Once, 99.0),
            20.0,
            "and holds after the last"
        );
        assert_eq!(
            at_time(&[[2.0, 7.0]], Mode::Once, 0.0),
            7.0,
            "one key is a constant"
        );
        assert_eq!(at_time(&[], Mode::Once, 5.0), 0.0, "no keys is nothing");
        assert_eq!(
            at_time(&[[1.0, 1.0], [1.0, 2.0]], Mode::Once, 1.0),
            2.0,
            "two keys at one instant: the later wins rather than dividing by zero"
        );
    }

    #[test]
    fn a_looping_curve_starts_again_and_a_ping_pong_one_runs_back() {
        let keys = [[0.0, 0.0], [2.0, 10.0]];
        assert_eq!(at_time(&keys, Mode::Loop, 2.0), 10.0);
        assert_eq!(at_time(&keys, Mode::Loop, 3.0), 5.0);
        assert_eq!(
            at_time(&keys, Mode::Loop, 4.0),
            10.0,
            "the seam belongs to the end of the cycle"
        );
        assert_eq!(at_time(&keys, Mode::Loop, 5.0), 5.0);
        assert_eq!(at_time(&keys, Mode::PingPong, 3.0), 5.0);
        assert_eq!(at_time(&keys, Mode::PingPong, 4.0), 0.0, "home again");
        assert_eq!(at_time(&keys, Mode::PingPong, 5.0), 5.0);
        // A track with no length does not divide by zero in either mode.
        let still = [[1.0, 4.0], [1.0, 5.0]];
        assert_eq!(at_time(&still, Mode::Loop, 9.0), 5.0);
        assert_eq!(at_time(&still, Mode::PingPong, 9.0), 5.0);
        // A clock at exactly a key is the key's value, not one side of it.
        for (t, expected) in [(0.0, 0.0), (1.0, 5.0), (2.0, 10.0)] {
            assert_eq!(
                at_time(&[[0.0, 0.0], [1.0, 5.0], [2.0, 10.0]], Mode::Once, t),
                expected
            );
        }
    }

    #[test]
    fn a_smooth_curve_is_threejs_cubic_interpolant_to_the_last_digit() {
        // The numbers are three@0.185.1's own output — `KeyframeTrack` with
        // `InterpolateSmooth`, evaluated through `CubicInterpolant.evaluate` —
        // not this implementation's expectations. A scene written against
        // three.js has to draw the same picture here, so the reference is the
        // library and not a hand-computed spline.
        //
        // Keys [0, 1, 3] / [0, 10, 20], `Mode::Once` (three.js's LoopOnce,
        // whose endings are ZeroSlope at both ends).
        let keys = [[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]];
        for (t, expected) in [
            (0.25, 1.210_937_5),
            (0.5, 4.062_5),
            (1.0, 10.0),
            (1.5, 13.437_5),
            (2.0, 16.25),
            (2.5, 18.437_5),
            (3.0, 20.0),
        ] {
            let got = at_time_with(&keys, Mode::Once, Interpolation::Smooth, t);
            assert!(
                (got - expected).abs() < 1e-9,
                "at {t} s the spline reads {got}, and three.js reads {expected}"
            );
        }
        // Two keys with a one-shot action: both endings are ZeroSlope, which
        // substitutes the interval's own key for the missing neighbour
        // (`iPrev = i1`, `tPrev = t1` in the library). These numbers are
        // three@0.185.1's for the same two keys.
        let pair = [[0.0, 0.0], [2.0, 10.0]];
        for (t, expected) in [
            (0.25, 0.361_328_1),
            (0.5, 1.328_125),
            (1.0, 4.375),
            (1.5, 7.734_375),
            (1.75, 9.091_797),
        ] {
            // PingPong picks the same pair of endings as Once.
            let got = at_time_with(&pair, Mode::PingPong, Interpolation::Smooth, t);
            assert!(
                (got - expected).abs() < 1e-5,
                "two keys at {t} s: midori {got}, three.js {expected}"
            );
        }
        // And it is NOT the straight line: at 0.25 s the linear curve says
        // 2.5, so a test that passed with Linear would prove nothing.
        assert!(
            (at_time(&keys, Mode::Once, 0.25) - 1.210_937_5).abs() > 1.0,
            "the smooth curve has to differ from the linear one, or it is not a curve"
        );
    }

    #[test]
    fn a_looping_smooth_track_starts_flat_and_wraps_from_the_second_round() {
        // three.js chooses the spline's endings from the action's loop mode **and
        // its round** (`AnimationAction::_setEndings`): a repeat's first round
        // starts with ZeroSlopeEnding (`_setEndings(true, repetitions === 0,
        // …)`, and `repetitions` is Infinity — `zeroSlopeAtStart` defaults to
        // true) while its end already wraps; only once the clock passes the last
        // key does `_setEndings(false, false, …)` make both ends wrap. A
        // ping-pong turns round at both ends on every round.
        //
        // The keys are ASYMMETRIC on purpose. With the symmetric pair this test
        // used to carry, ZeroSlope-first and WrapAround-first give the same
        // numbers and the difference is invisible — which is how the first-round
        // rule went missing in the first place (two independent review lanes
        // measured it: 133 of 200 random points differed by up to 2.18 units).
        //
        // Every number is three@0.185.1's own: the first-round column through
        // `CubicInterpolant` with `{ZeroSlope, WrapAround}`, the steady column
        // through a real `AnimationMixer` past one span, and the ping-pong column
        // through the mixer too.
        let keys = [[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]];
        for (t, first) in [
            (0.25, 1.210_937_5),
            (0.5, 4.062_5),
            (0.75, 7.382_812_5),
            (1.0, 10.0),
            (2.0, 17.5),
            (2.5, 19.843_75),
        ] {
            let got = at_time_with(&keys, Mode::Loop, Interpolation::Smooth, t);
            assert!(
                (got - first).abs() < 1e-6,
                "first round at {t} s: midori {got}, three.js {first}"
            );
        }
        // The second round and everything after it: the clock is past the last
        // key, so both ends wrap — three.js's `_setEndings(false, false, …)`.
        for (t, steady) in [(3.25, 1.562_5), (3.5, 4.375), (4.5, 13.906_25), (5.0, 17.5)] {
            let got = at_time_with(&keys, Mode::Loop, Interpolation::Smooth, t);
            assert!(
                (got - steady).abs() < 1e-6,
                "steady round at {t} s: midori {got}, three.js {steady}"
            );
        }
        // And the first round really does differ from the steady one — the
        // assertion that makes the rule visible.
        assert!(
            (at_time_with(&keys, Mode::Loop, Interpolation::Smooth, 0.25)
                - at_time_with(&keys, Mode::Loop, Interpolation::Smooth, 3.25))
            .abs()
                > 0.1,
            "the first round starts flat, the steady one wraps; they must not agree"
        );
        // A ping-pong turns round at both ends every round (three.js's
        // `_setEndings(…, pingPong = true)`), so its own numbers never move.
        for (t, fold) in [
            (0.25, 1.210_937_5),
            (1.5, 13.437_5),
            (2.0, 16.25),
            (3.5, 18.437_5),
        ] {
            let got = at_time_with(&keys, Mode::PingPong, Interpolation::Smooth, t);
            assert!(
                (got - fold).abs() < 1e-6,
                "ping-pong at {t} s: midori {got}, three.js {fold}"
            );
        }
    }

    #[test]
    fn a_steady_round_borrows_the_other_end() {
        // WrapAroundEnding at both ends: `tPrev = t0 + pp[len-2] - pp[len-1]`,
        // one full span before the first key, and `tNext = t1 + pp[1] - pp[0]`,
        // one span after the last. Reference values from three@0.185.1's
        // `CubicInterpolant` asked directly with `{WrapAround, WrapAround}`.
        //
        // NOT through three.js's `AnimationMixer`: a two-key track has one
        // interval, so the mixer's `CubicInterpolant` keeps the first round's
        // weights for ever and never reaches this pair (measured 0.361328125
        // here where the settings say 0.83984375). These are the settings'
        // values, which is what `at_time_with` documents it returns.
        //
        // The first round of the same keys starts flat (`{ZeroSlope,
        // WrapAround}`) and reads 0.3613281 at 0.25 s — pinned in
        // `a_looping_smooth_track_starts_flat_and_wraps_from_the_second_round`.
        let keys = [[0.0, 0.0], [2.0, 10.0]];
        for (t, expected) in [
            (2.25, 0.839_843_8),
            (2.5, 2.031_25),
            (3.0, 5.0),
            (3.5, 7.968_75),
            (3.75, 9.160_156_3),
        ] {
            let got = at_time_with(&keys, Mode::Loop, Interpolation::Smooth, t);
            assert!(
                (got - expected).abs() < 1e-6,
                "at {t} s the seam-borrowing curve reads {got}, three.js reads {expected}"
            );
        }
    }

    #[test]
    fn a_discrete_track_holds_the_previous_key_until_the_next_begins() {
        // three.js's DiscreteInterpolant returns the sample that preceded the
        // interval. Keys [0, 1, 3] / [0, 10, 20]: the value is 0 up to (not
        // including) 1 s, 10 from 1 s to 3 s, 20 at the end.
        let keys = [[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]];
        for (t, expected) in [
            (0.25, 0.0),
            (0.5, 0.0),
            (1.0, 10.0),
            (2.5, 10.0),
            (3.0, 20.0),
        ] {
            assert_eq!(
                at_time_with(&keys, Mode::Once, Interpolation::Discrete, t),
                expected,
                "at {t} s"
            );
        }
        // A looping step function holds the LAST key at the seam, not the one
        // before it: the seam belongs to the cycle that just finished, which is
        // what `linear` and `smooth` show there too. Without this the seam is a
        // one-frame platform at the second-to-last value.
        assert_eq!(
            at_time_with(&keys, Mode::Loop, Interpolation::Discrete, 3.0),
            20.0,
            "at exactly one span the step function shows the last key"
        );
        assert_eq!(
            at_time_with(&keys, Mode::Loop, Interpolation::Discrete, 3.001),
            0.0,
            "just past the seam it is back to the step after the first key"
        );
    }

    #[test]
    fn a_track_at_the_top_of_the_number_range_still_answers_a_finite_value() {
        // Keys whose span overflows f64 (t1 - t0 = inf) would make every Hermite
        // weight a division by infinity. three.js's own CubicInterpolant returns
        // NaN for the whole track there (measured); the answer here is a finite
        // number, because a picture that silently becomes empty is worse than a
        // curve with no measurable slope.
        // Three keys, because the guard only matters where an interval's own
        // half-width overflows while a NEIGHBOUR's gap is still finite: that is
        // the shape where an infinite weight would meet a finite value and the
        // product turns into NaN.
        let keys = [[-1e308, 0.0], [1e308, 1.0], [1.7e308, 2.0]];
        for t in [0.0, 1e-9, 0.5, 1e307] {
            for mode in [Mode::Once, Mode::Loop, Mode::PingPong] {
                let value = at_time_with(&keys, mode, Interpolation::Smooth, t);
                assert!(
                    value.is_finite(),
                    "{mode:?} at {t} gave {value}: the weights have to survive a span that overflows"
                );
            }
        }
    }

    #[test]
    fn a_track_that_repeats_a_timestamp_does_not_fill_the_scene_with_nan() {
        // A degenerate neighbour interval (two keys at one instant) has no
        // slope to take a tangent from. three.js divides by it; here the
        // weight is zero and the neighbour contributes nothing, so the curve
        // stays finite and the scene keeps drawing.
        let keys = [[0.0, 0.0], [1.0, 10.0], [1.0, 12.0], [2.0, 20.0]];
        for t in [0.0, 0.25, 0.5, 0.999, 1.0, 1.5, 2.0] {
            let value = at_time_with(&keys, Mode::Once, Interpolation::Smooth, t);
            assert!(
                value.is_finite(),
                "the curve went {value} at {t} s: a repeated timestamp is a flat step, not NaN"
            );
        }
    }

    #[test]
    fn two_tracks_on_one_axis_are_a_weighted_mean_not_a_race() {
        // The point of a blend: half walking, half running is a pose in
        // between, not whichever system ran last.
        assert_eq!(blend(&[(0.0, 1.0), (10.0, 1.0)]), Some(5.0));
        assert_eq!(blend(&[(0.0, 3.0), (10.0, 1.0)]), Some(2.5));
        assert_eq!(blend(&[(10.0, 1.0)]), Some(10.0));
        // A track at weight zero contributes nothing, and a set of tracks that
        // all weigh nothing is not a value of zero: it is no answer, and the
        // axis keeps what it had.
        assert_eq!(blend(&[(10.0, 0.0)]), None);
        assert_eq!(blend(&[]), None);
        // Negative values blend like any other.
        assert_eq!(blend(&[(-4.0, 1.0), (4.0, 1.0)]), Some(0.0));
    }

    #[test]
    fn a_machine_fades_between_its_states_and_snaps_when_it_has_no_fade() {
        let machine = Machine {
            keys: vec![("walk".to_owned(), 0.0), ("run".to_owned(), 2.0)],
            fade: 0.5,
        };
        // Before the first key the first state plays — there is nothing to
        // fade from.
        assert_eq!(machine.weights_at(-1.0)["walk"], 1.0);
        assert_eq!(machine.state_at(1.0), Some("walk"));
        // The switch: half and half, summing to one.
        let half = machine.weights_at(2.25);
        assert!((half["walk"] - 0.5).abs() < 1e-6, "{half:?}");
        assert!((half["run"] - 0.5).abs() < 1e-6, "{half:?}");
        let sum: f32 = half.values().sum();
        assert!(
            (sum - 1.0).abs() < 1e-6,
            "a cross-fade loses nothing: {half:?}"
        );
        // And after it, the new state alone.
        assert_eq!(machine.weights_at(2.5)["run"], 1.0);
        assert_eq!(machine.weights_at(9.0)["run"], 1.0);
        assert_eq!(machine.state_at(9.0), Some("run"));
        // No fade is a snap, at the key exactly.
        let snappy = Machine {
            keys: machine.keys.clone(),
            fade: 0.0,
        };
        assert_eq!(snappy.weights_at(1.999)["walk"], 1.0);
        assert_eq!(snappy.weights_at(2.0)["run"], 1.0);
        // A machine with no states says nothing rather than panicking.
        let empty = Machine {
            keys: vec![],
            fade: 0.5,
        };
        assert!(empty.weights_at(1.0).is_empty());
        assert_eq!(empty.state_at(1.0), None);
    }

    #[test]
    fn a_blend_of_huge_weights_is_the_weighted_mean_not_infinity() {
        // Two finite weights can overflow while multiplying: the answer is an
        // ordinary mean, not infinity. (Measured by the m23 harness before the
        // normalization: `blend([(3, 8.9e307), (5, 8.9e307)])` was `Some(inf)`.)
        let blended = blend(&[(3.0, 8.9e307), (5.0, 8.9e307)]).unwrap();
        assert!(
            (blended - 4.0).abs() < 1e-9,
            "the weighted mean of equal huge weights is 4, not {blended}"
        );
        // And two weights whose *sum* overflows are still refused: there is no
        // finite mean to give.
        assert!(blend(&[(0.0, f64::MAX), (0.0, f64::MAX)]).is_none());
    }

    #[test]
    fn a_non_finite_clock_is_not_a_position() {
        // `at_time_with` is a public function; a caller can hand in a NaN (an
        // `f64::NAN` scene clock, a division of its own). Every curve carries it
        // through except the step function, which without its own arm compared
        // NaN against the last key (always false) and answered with the
        // previous key — a value where there is no answer at all.
        let keys = [[0.0, 0.0], [1.0, 10.0]];
        for interpolation in [
            Interpolation::Linear,
            Interpolation::Smooth,
            Interpolation::Discrete,
        ] {
            let value = at_time_with(&keys, Mode::Loop, interpolation, f64::NAN);
            assert!(
                value.is_nan(),
                "{interpolation:?} answered {value} for a NaN clock; it has to say NaN"
            );
        }
    }

    /// The keys every vector test below uses: three keys, three components.
    ///
    /// three.js's `VectorKeyframeTrack` takes flat values, so the reference
    /// script's `[0, 10, 20,  5, 0, -5,  1, 2, 3]` is these three triples —
    /// key 0 is `[0, 10, 20]`, key 1 is `[5, 0, -5]`, key 2 is `[1, 2, 3]`.
    fn vector_keys() -> Vec<[f64; 4]> {
        vec![
            [0.0, 0.0, 10.0, 20.0],
            [1.0, 5.0, 0.0, -5.0],
            [3.0, 1.0, 2.0, 3.0],
        ]
    }

    fn vector_track(interpolation: Interpolation, mode: Mode) -> VectorTrack {
        VectorTrack {
            target: "probe".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            interpolation,
            keys: vector_keys(),
            mode,
            weight: 1.0,
            state: None,
        }
    }

    /// Every axis of a reading, against the library's own three-wide buffer.
    fn assert_vector(got: [f64; 3], want: [f64; 3], t: f64, what: &str) {
        for (axis, (got, want)) in got.iter().zip(want.iter()).enumerate() {
            assert!(
                (got - want).abs() < 1e-5,
                "{what} at {t} s axis {axis}: midori {got}, three.js {want}"
            );
        }
    }

    #[test]
    fn a_vector_track_reads_three_axes_off_one_clock() {
        // three@0.185.1's `VectorKeyframeTrack` over those keys, read through
        // `createInterpolant` with a three-wide buffer.
        let track = vector_track(Interpolation::Linear, Mode::Once);
        for (t, want) in [
            (0.5, [2.5, 5.0, 7.5]),
            (1.5, [4.0, 0.5, -3.0]),
            (2.5, [2.0, 1.5, 1.0]),
        ] {
            assert_vector(track.value_at(t), want, t, "linear");
        }
        // The ends are the keys themselves, as `once` says.
        assert_vector(track.value_at(-1.0), [0.0, 10.0, 20.0], -1.0, "before");
        assert_vector(track.value_at(9.0), [1.0, 2.0, 3.0], 9.0, "after");
    }

    #[test]
    fn a_smooth_vector_track_is_three_curves_sharing_one_ending_pair() {
        // Each axis is a cubic through that axis's own values, and all three
        // share the ending pair the mode and round pick — a one-shot's
        // `{ZeroSlope, ZeroSlope}`. Values from three@0.185.1's
        // `VectorKeyframeTrack` with `InterpolateSmooth` and that pair.
        let track = vector_track(Interpolation::Smooth, Mode::Once);
        for (t, want) in [
            (0.25, [0.710_937_5, 8.648_437_5, 16.585_937_5]),
            (0.5, [2.312_5, 5.562_5, 8.812_5]),
            (1.5, [4.890_625, -1.0, -6.890_625]),
            (2.5, [2.046_875, 1.125, 0.203_125]),
        ] {
            assert_vector(track.value_at(t), want, t, "smooth/once");
        }
    }

    #[test]
    fn a_looping_vector_track_obeys_the_first_round_rule_too() {
        // The per-axis decision is the same one `at_time_with` makes, so the
        // first round of a repeat starts flat here as well. Values from the
        // library with `{ZeroSlope, WrapAround}` (first round).
        let track = vector_track(Interpolation::Smooth, Mode::Loop);
        for (t, want) in [
            (0.25, [0.710_937_5, 8.648_437_5, 16.585_937_5]),
            (0.5, [2.312_5, 5.562_5, 8.812_5]),
            (2.5, [1.484_375, 1.406_25, 1.328_125]),
        ] {
            assert_vector(track.value_at(t), want, t, "smooth/loop first round");
        }
    }

    #[test]
    fn a_discrete_vector_track_holds_all_three_axes_of_one_key() {
        // A step function steps all three axes at once: three scalars read
        // separately would step at the same instants, but the point of the
        // type is that one key is read and its triple handed over.
        let track = vector_track(Interpolation::Discrete, Mode::Once);
        for (t, want) in [
            (0.5, [0.0, 10.0, 20.0]),
            (1.5, [5.0, 0.0, -5.0]),
            (3.0, [1.0, 2.0, 3.0]),
        ] {
            assert_vector(track.value_at(t), want, t, "discrete");
        }
    }

    /// sin(45) = cos(45) = FRAC_1_SQRT_2, which is what a quarter turn writes.
    fn rotation_track(interpolation: Interpolation, mode: Mode) -> RotationTrack {
        RotationTrack {
            target: "probe".into(),
            clock: TrackClock::Scene,
            interpolation,
            keys: rotation_keys(),
            mode,
            weight: 1.0,
            state: None,
        }
    }

    fn assert_quat(got: Quaternion, want: Quaternion, t: f64, what: &str) {
        for (index, (got, want)) in got.iter().zip(want.iter()).enumerate() {
            assert!(
                (got - want).abs() < 1e-5,
                "{what} at {t} s component {index}: midori {got}, three.js {want}"
            );
        }
    }

    #[test]
    fn a_rotation_track_slerps_between_its_keys_like_threejs_does() {
        // Values from three@0.185.1's `QuaternionKeyframeTrack` with
        // `InterpolateLinear` (which is slerp for a quaternion track).
        let track = rotation_track(Interpolation::Linear, Mode::Once);
        for (t, want) in [
            (0.25, [0.0, 0.195_090_3, 0.0, 0.980_785_3]),
            (0.5, [0.0, 0.382_683_4, 0.0, 0.923_879_5]),
            (0.75, [0.0, 0.555_570_2, 0.0, 0.831_469_6]),
            (
                1.0,
                [
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                    0.0,
                    std::f64::consts::FRAC_1_SQRT_2,
                ],
            ),
            (1.5, [0.107_698_8, 0.560_864_7, 0.0, 0.820_872_5]),
            (2.0, [0.210_451_1, 0.388_863, 0.0, 0.896_937]),
            (2.5, [0.303_537_8, 0.199_001_4, 0.0, 0.931_806_4]),
            (3.0, [0.382_683_4, 0.0, 0.0, 0.923_879_5]),
        ] {
            assert_quat(track.value_at(t), want, t, "slerp");
        }
        // And it is NOT the component mean of the two keys: a straight line
        // through them is shorter than a unit quaternion.
        let a = quaternion_of(&rotation_keys()[0]);
        let b = quaternion_of(&rotation_keys()[1]);
        let mean = [
            (a[0] + b[0]) / 2.0,
            (a[1] + b[1]) / 2.0,
            (a[2] + b[2]) / 2.0,
            (a[3] + b[3]) / 2.0,
        ];
        let got = track.value_at(0.5);
        let distance: f64 = (0..4).map(|i| (got[i] - mean[i]).abs()).sum();
        assert!(
            distance > 0.01,
            "slerp has to differ from the component mean at half way, got {got:?} vs {mean:?}"
        );
        let length = (got.iter().map(|v| v * v).sum::<f64>()).sqrt();
        assert!(
            (length - 1.0).abs() < 1e-9,
            "a slerped quaternion is a unit one"
        );
    }

    #[test]
    fn a_rotation_track_takes_the_shorter_arc_when_two_keys_are_opposite() {
        // q and -q are the same rotation; three.js flips the second key when
        // the dot product is negative so the picture turns the short way. With
        // a raw lerp the two keys cancel and the orientation vanishes.
        let track = RotationTrack {
            target: "probe".into(),
            clock: TrackClock::Scene,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 0.0, -1.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        };
        assert_quat(track.value_at(0.5), [0.0, 0.0, 0.0, 1.0], 0.5, "q vs -q");
        assert_quat(track.value_at(0.25), [0.0, 0.0, 0.0, 1.0], 0.25, "q vs -q");
    }

    #[test]
    fn a_rotation_track_reads_its_clock_the_way_the_scalar_kind_does() {
        // `once` holds, `loop` repeats, `ping-pong` folds, and the seam belongs
        // to the cycle that just finished — the same rules `at_time_with`
        // pins for a scalar track.
        let once = rotation_track(Interpolation::Linear, Mode::Once);
        assert_quat(
            once.value_at(-1.0),
            quaternion_of(&rotation_keys()[0]),
            -1.0,
            "before",
        );
        assert_quat(
            once.value_at(9.0),
            quaternion_of(&rotation_keys()[2]),
            9.0,
            "after",
        );
        let looping = rotation_track(Interpolation::Linear, Mode::Loop);
        // One span is 3 s, so t = 4 s is 1 s into the next cycle.
        assert_quat(looping.value_at(4.0), once.value_at(1.0), 4.0, "loop");
        assert_quat(
            looping.value_at(3.0),
            quaternion_of(&rotation_keys()[2]),
            3.0,
            "the seam is the last key",
        );
        let pong = rotation_track(Interpolation::Linear, Mode::PingPong);
        assert_quat(pong.value_at(4.0), once.value_at(2.0), 4.0, "ping-pong");
    }

    #[test]
    fn a_non_finite_rotation_clock_still_answers_an_orientation() {
        // The scalar kind returns NaN for a NaN clock and its test asserts
        // that. A rotation cannot: a NaN quaternion poisons the node's
        // transform for the rest of the run, so this kind answers with the key
        // that brackets the clock. Different answer, same reason — there is no
        // number to give.
        let track = rotation_track(Interpolation::Linear, Mode::Loop);
        for t in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let q = track.value_at(t);
            let length = (q.iter().map(|v| v * v).sum::<f64>()).sqrt();
            assert!(
                (length - 1.0).abs() < 1e-9,
                "at {t} the track answered {q:?}, which is not a unit quaternion"
            );
        }
    }

    #[test]
    fn a_discrete_rotation_holds_the_previous_key_until_the_next_begins() {
        let track = rotation_track(Interpolation::Discrete, Mode::Once);
        assert_quat(
            track.value_at(0.5),
            quaternion_of(&rotation_keys()[0]),
            0.5,
            "discrete holds the first key",
        );
        assert_quat(
            track.value_at(1.5),
            quaternion_of(&rotation_keys()[1]),
            1.5,
            "discrete steps at the second key",
        );
        assert_quat(
            track.value_at(3.0),
            quaternion_of(&rotation_keys()[2]),
            3.0,
            "discrete reaches the last key",
        );
    }

    #[test]
    fn a_very_large_but_finite_rotation_is_normalised_not_silently_dropped() {
        // `check` refuses a zero key but accepts `[1e200, 0, 0, 0]` — every
        // component is finite and the raw length is infinite, not zero. Without
        // the scale-first guard in `normalise` the square overflows and the
        // answer falls back to the identity: a 180-degree orientation quietly
        // becomes no turn at all. The mutation lane measured the guard with no
        // test behind it.
        assert_quat(
            normalise([1.0e200, 0.0, 0.0, 0.0]),
            [1.0, 0.0, 0.0, 0.0],
            0.0,
            "a huge component is still a rotation",
        );
        // And the proportions are kept: scaling by the largest component must
        // not change the ratio between the parts.
        let scaled = normalise([1.0e308, 1.0e308, 0.0, 0.0]);
        let ratio = scaled[1] / scaled[0];
        assert!(
            (ratio - 1.0).abs() < 1e-9,
            "the proportions are the input's, got {scaled:?}"
        );
        let length = (scaled.iter().map(|v| v * v).sum::<f64>()).sqrt();
        assert!((length - 1.0).abs() < 1e-9, "and the answer is a unit one");
    }
    #[test]
    fn several_rotation_tracks_are_slerped_together_not_averaged() {
        // three.js's `PropertyMixer` slerps each later contribution in by
        // `weight / accumulated_weight`. Two tracks at equal weight therefore
        // land half way round, and the result is still a unit quaternion.
        //
        // Equal weights are the one case where slerp and a normalised lerp
        // agree exactly (at t = 0.5 the two formulas are the same number), so
        // the equal-weight case alone cannot tell the two mixings apart — the
        // mutation lane swapped slerp for a component lerp and every assertion
        // stayed green. The unequal weights below are three.js's own answers
        // from `PropertyMixer` (`slerp(b, w_b / (w_a + w_b))`), where the two
        // differ in the fourth decimal.
        let half: Quaternion = [
            0.0,
            std::f64::consts::FRAC_1_SQRT_2,
            0.0,
            std::f64::consts::FRAC_1_SQRT_2,
        ];
        let two = blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 1.0), (half, 1.0)]).unwrap();
        assert_quat(
            two,
            [0.0, 0.382_683_4, 0.0, 0.923_879_5],
            0.0,
            "two at equal weight",
        );
        let length = (two.iter().map(|v| v * v).sum::<f64>()).sqrt();
        assert!(
            (length - 1.0).abs() < 1e-9,
            "a mixed rotation stays a unit one"
        );
        // Unequal weights: three.js's `PropertyMixer` for weights 1 and 3 gives
        // a three-quarter turn; the slerp and the lerp disagree there.
        let heavy = blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 1.0), (half, 3.0)]).unwrap();
        assert_quat(
            heavy,
            [0.0, 0.555_570_2, 0.0, 0.831_469_6],
            0.0,
            "1 against 3 slerps three quarters of the way",
        );
        let light = blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 3.0), (half, 1.0)]).unwrap();
        assert_quat(
            light,
            [0.0, 0.195_090_3, 0.0, 0.980_785_3],
            0.0,
            "3 against 1 slerps a quarter of the way",
        );
        // And the slerp is NOT the component mean at those weights: a mean of
        // 1 and 3 gives the same numbers as an equal one, which is why the
        // equal-weight case alone proves nothing.
        let mean = [
            (0.0 * 1.0 + half[0] * 3.0) / 4.0,
            (0.0 * 1.0 + half[1] * 3.0) / 4.0,
            (0.0 * 1.0 + half[2] * 3.0) / 4.0,
            (1.0 * 1.0 + half[3] * 3.0) / 4.0,
        ];
        let mut mean = mean;
        let length = (mean.iter().map(|v| v * v).sum::<f64>()).sqrt();
        for part in mean.iter_mut() {
            *part /= length;
        }
        let apart: f64 = (0..4).map(|i| (heavy[i] - mean[i]).abs()).sum();
        assert!(
            apart > 0.001,
            "the 1:3 mix has to differ from the normalised weighted mean, got {heavy:?} vs {mean:?}"
        );
        // A weight-zero contribution is skipped, and nothing at all is no answer.
        let one = blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 1.0), (half, 0.0)]).unwrap();
        assert_quat(one, [0.0, 0.0, 0.0, 1.0], 0.0, "zero weight is skipped");
        assert_eq!(blend_rotations(&[]), None);
        // The same overflow guard `blend` carries: two weights at the top of
        // the f64 range make the total infinite and the second contribution
        // would be dropped. `blend` answers None there, so this has to too.
        assert_eq!(
            blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 1.0e308), (half, 1.0e308)]),
            None,
            "a total that overflows is no answer, as in `blend`"
        );
        // The component mean would shorten this pair; slerp keeps it unit.
        assert!(
            (blend_rotations(&[([0.0, 0.0, 0.0, 1.0], 1.0), (half, 1.0)]).unwrap()[3]) < 0.99,
            "half way round a quarter turn is a 22.5-degree turn"
        );
    }

    #[test]
    fn a_morph_track_reads_its_weight_off_the_scalar_curve() {
        // A morph weight is one number, so it is read through `at_time_with` —
        // the same function an `anim.track` uses, which is where the ending
        // rule, the seam and the step function come from.
        let track = MorphTrack {
            target: "shape".into(),
            target_name: Some("tall".into()),
            index: None,
            clock: TrackClock::Scene,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [1.0, 1.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        };
        assert!((track.value_at(0.0) - 0.0).abs() < 1e-9);
        assert!((track.value_at(0.5) - 0.5).abs() < 1e-9);
        assert!((track.value_at(1.0) - 1.0).abs() < 1e-9);
        // `once` holds after the last key.
        assert!((track.value_at(9.0) - 1.0).abs() < 1e-9);
        // and `loop` repeats it.
        let looping = MorphTrack {
            mode: Mode::Loop,
            ..track.clone()
        };
        assert!((looping.value_at(1.5) - 0.5).abs() < 1e-9);
    }
}
