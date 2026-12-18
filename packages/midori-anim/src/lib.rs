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

use std::collections::BTreeMap;

use bevy::app::App;
use bevy::ecs::prelude::{Commands, Entity, ParamSet, Query, Res, With, Without};
use bevy::transform::prelude::Transform;
use bevy::world_serialization::WorldAssetRoot;
use midori_plugin::{
    MaterialWish, MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneNode,
    SceneNodeRef, ScenePlugin, bundled_manifest, parse_config,
};

// Everything a document can say about animation lives in `midori-anim-core`,
// which compiles where Bevy does not (`wasm32-wasip2`): the curves, the
// quaternions, the state machine and the config types are all there. This
// crate is the Bevy half — the plugin, the tick, and the `Component` impls
// that let a track live in the world.
pub use midori_anim_core::*;
/// The scene's clock, re-exported: the contract owns it, because more than one
/// plugin needs the same time.
pub use midori_plugin::{SceneClock, SceneFrame};

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// What the tick gathers per axis before blending.
type AxisContributions = [Vec<(f64, f64)>; 3];

/// The plugin: `anim.track`.
pub struct AnimPlugin {
    manifest: PluginManifest,
}

impl Default for AnimPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl AnimPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for AnimPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            "anim.fsm" => {
                let config = parse_config::<MachineConfig>(node)?;
                config.check(node)?;
                // One machine per scene. The blend system reads the first one it
                // finds, so a second would make "which state are we in" depend
                // on document order — measured: two scenes differing only in the
                // order of two machines put the cube in different places, and
                // `validate` said nothing.
                if ctx.world_scope(|world| {
                    #[allow(unused_mut)]
                    let mut query = world.query::<&Machine>();
                    !query.iter(world).next().is_none()
                }) {
                    return Err(MountError::config(
                        node,
                        "a scene has one `anim.fsm`; this one is the second",
                    ));
                }
                ctx.insert(Machine {
                    keys: config.keys,
                    fade: config.fade,
                });
                Ok(())
            }
            "anim.track" => {
                let config = parse_config::<TrackConfig>(node)?;
                config.check(node)?;
                if let Some(state) = &config.state {
                    // The machine is a sibling that has to be mounted first,
                    // for the same reason a track goes below the node it moves:
                    // a scene is a document whose order is readable, and a
                    // track waiting for a machine to appear is a track that
                    // does nothing with no way to say so.
                    let known = ctx.world_scope(|world| {
                        world
                            .query::<&Machine>()
                            .iter(world)
                            .any(|machine| machine.keys.iter().any(|(name, _)| name == state))
                    });
                    if !known {
                        return Err(MountError::config(
                            node,
                            format!(
                                "`state` names `{state}`, which no machine in the scene has yet: \
                                 write the `anim.fsm` above the tracks that use it"
                            ),
                        ));
                    }
                }
                // The dispatcher gives every mounted node a `SceneNodeRef`
                // carrying its document id, so the target is found by the name
                // the document uses — and a track written above its target is
                // refused here, by name, rather than doing nothing for ever.
                let found = ctx.world_scope(|world| {
                    world
                        .query::<&SceneNodeRef>()
                        .iter(world)
                        .any(|reference| reference.id == config.target)
                });
                if !found {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`target` names `{}`, which is not mounted yet: write the track after the node it moves",
                            config.target
                        ),
                    ));
                }
                // The same collision seen from the other side: a vector already
                // mounted on this node and property makes this scalar a second
                // answer, and document order does not pick between them.
                let clashing = ctx.world_scope(|world| {
                    let vector = world.query::<&VectorTrack>().iter(world).any(|track| {
                        track.target == config.target && track.property == config.property
                    });
                    // A quaternion track owns the whole orientation, so any
                    // scalar track that writes rotation collides with it.
                    let rotation = config.property == Property::Rotation
                        && world
                            .query::<&RotationTrack>()
                            .iter(world)
                            .any(|track| track.target == config.target);
                    vector || rotation
                });
                if clashing {
                    // Two things can refuse a scalar here and they are not the
                    // same kind: saying `anim.vector` when the answer is
                    // `anim.rotation` sends the reader looking for a node that
                    // is not in the scene (measured on the real binary).
                    let other = ctx.world_scope(|world| {
                        if world.query::<&VectorTrack>().iter(world).any(|track| {
                            track.target == config.target && track.property == config.property
                        }) {
                            "anim.vector"
                        } else {
                            "anim.rotation"
                        }
                    });
                    return Err(MountError::config(
                        node,
                        format!(
                            "`{}` already has an `{other}` on {:?}: one property is one answer, and a scalar axis cannot share it with a whole-orientation track",
                            config.target, config.property,
                        ),
                    ));
                }
                ctx.insert(Track {
                    target: config.target,
                    property: config.property,
                    clock: config.clock,
                    axis: config.axis,
                    interpolation: config.interpolation,
                    keys: config.keys,
                    mode: config.mode,
                    weight: config.weight,
                    state: config.state,
                });
                Ok(())
            }
            "anim.vector" => {
                let config = parse_config::<VectorConfig>(node)?;
                config.check(node)?;
                // A vector track and a scalar track may never share a node and a
                // property: there is no reading of "the x axis says 1 and the
                // vector says 2" that is not a coin toss, and document order is
                // not a tie-breaker. That has to be checked in BOTH directions —
                // this arm sees a scalar mounted above it, and the scalar arm
                // below sees this vector — because the dispatcher mounts nodes
                // one at a time and whichever arrives second is the only one
                // that can see the first. Checked here for the earlier scalar;
                // the scalar arm checks for an earlier vector.
                let clashing = ctx.world_scope(|world| {
                    let scalar = world.query::<&Track>().iter(world).any(|track| {
                        track.target == config.target && track.property == config.property
                    });
                    let rotation = config.property == Property::Rotation
                        && world
                            .query::<&RotationTrack>()
                            .iter(world)
                            .any(|track| track.target == config.target);
                    scalar || rotation
                });
                if clashing {
                    let other = ctx.world_scope(|world| {
                        if world.query::<&Track>().iter(world).any(|track| {
                            track.target == config.target && track.property == config.property
                        }) {
                            "anim.track"
                        } else {
                            "anim.rotation"
                        }
                    });
                    return Err(MountError::config(
                        node,
                        format!(
                            "`{}` already has an `{other}` on {:?}: one property is one answer, and a vector cannot share it with a whole-orientation track",
                            config.target, config.property,
                        ),
                    ));
                }
                // The machine and the target have to be there already, for the
                // same reasons the scalar track enforces them.
                if let Some(name) = &config.state {
                    let known = ctx.world_scope(|world| {
                        world
                            .query::<&Machine>()
                            .iter(world)
                            .any(|machine| machine.keys.iter().any(|(state, _)| state == name))
                    });
                    if !known {
                        return Err(MountError::config(
                            node,
                            format!(
                                "`state` names `{name}`, which no machine in the scene has yet: write the `anim.fsm` above the tracks that use it"
                            ),
                        ));
                    }
                }
                let found = ctx.world_scope(|world| {
                    world
                        .query::<&SceneNodeRef>()
                        .iter(world)
                        .any(|reference| reference.id == config.target)
                });
                if !found {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`target` names `{}`, which is not mounted yet: write the track after the node it moves",
                            config.target
                        ),
                    ));
                }
                ctx.insert(VectorTrack {
                    target: config.target,
                    property: config.property,
                    clock: config.clock,
                    interpolation: config.interpolation,
                    keys: config.keys,
                    mode: config.mode,
                    weight: config.weight,
                    state: config.state,
                });
                Ok(())
            }
            "anim.rotation" => {
                let config = parse_config::<RotationConfig>(node)?;
                config.check(node)?;
                // A scalar or vector track moving `rotation` and a rotation track
                // on the same node are two answers for one orientation, and
                // document order does not pick between them. Checked in both
                // directions for the same reason the scalar/vector pair is.
                let clashing = ctx.world_scope(|world| {
                    let scalar = world.query::<&Track>().iter(world).any(|track| {
                        track.target == config.target && track.property == Property::Rotation
                    });
                    let vector = world.query::<&VectorTrack>().iter(world).any(|track| {
                        track.target == config.target && track.property == Property::Rotation
                    });
                    scalar || vector
                });
                if clashing {
                    // Name the kind that is there, as the other arms do: "a
                    // scalar or vector track" leaves the reader to work out
                    // which one their document actually wrote.
                    let other = ctx.world_scope(|world| {
                        if world.query::<&Track>().iter(world).any(|track| {
                            track.target == config.target && track.property == Property::Rotation
                        }) {
                            "anim.track"
                        } else {
                            "anim.vector"
                        }
                    });
                    return Err(MountError::config(
                        node,
                        format!(
                            "`{}` already has an `{other}` on its rotation: a quaternion track and a set of Euler keys cannot both own one orientation",
                            config.target,
                        ),
                    ));
                }
                if let Some(name) = &config.state {
                    let known = ctx.world_scope(|world| {
                        world
                            .query::<&Machine>()
                            .iter(world)
                            .any(|machine| machine.keys.iter().any(|(state, _)| state == name))
                    });
                    if !known {
                        return Err(MountError::config(
                            node,
                            format!(
                                "`state` names `{name}`, which no machine in the scene has yet: write the `anim.fsm` above the tracks that use it"
                            ),
                        ));
                    }
                }
                let found = ctx.world_scope(|world| {
                    world
                        .query::<&SceneNodeRef>()
                        .iter(world)
                        .any(|reference| reference.id == config.target)
                });
                if !found {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`target` names `{}`, which is not mounted yet: write the track after the node it moves",
                            config.target
                        ),
                    ));
                }
                // Normalised once here rather than every frame: a document may
                // write an unnormalised rotation, and slerp's thresholds assume
                // unit length.
                let keys: Vec<[f64; 5]> = config
                    .keys
                    .into_iter()
                    .map(|key| {
                        let q = normalise(quaternion_of(&key));
                        [key[0], q[0], q[1], q[2], q[3]]
                    })
                    .collect();
                ctx.insert(RotationTrack {
                    target: config.target,
                    clock: config.clock,
                    interpolation: config.interpolation,
                    keys,
                    mode: config.mode,
                    weight: config.weight,
                    state: config.state,
                });
                Ok(())
            }
            "anim.morph" => {
                let config = parse_config::<MorphConfig>(node)?;
                config.check(node)?;
                // The model has to be mounted already — a morph track with no
                // model is a track that would never move anything, and the
                // other kinds all refuse that by name.
                let found = ctx.world_scope(|world| {
                    world
                        .query::<&SceneNodeRef>()
                        .iter(world)
                        .any(|reference| reference.id == config.target)
                });
                if !found {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`target` names `{}`, which is not mounted yet: write the track after the model it morphs",
                            config.target
                        ),
                    ));
                }
                if let Some(name) = &config.state {
                    let known = ctx.world_scope(|world| {
                        world
                            .query::<&Machine>()
                            .iter(world)
                            .any(|machine| machine.keys.iter().any(|(state, _)| state == name))
                    });
                    if !known {
                        return Err(MountError::config(
                            node,
                            format!(
                                "`state` names `{name}`, which no machine in the scene has yet: write the `anim.fsm` above the tracks that use it"
                            ),
                        ));
                    }
                }
                // Two morph tracks on one target are allowed and mixed by
                // weight, as two scalar tracks on one axis are: the tick
                // blends them. (Refusing the second one made `weight` a field
                // nothing could observe — a lone contributor's share
                // normalises to the whole value.)
                ctx.insert(MorphTrack {
                    target: config.target,
                    target_name: config.target_name,
                    index: config.index,
                    clock: config.clock,
                    interpolation: config.interpolation,
                    keys: config.keys,
                    mode: config.mode,
                    weight: config.weight,
                    state: config.state,
                });
                Ok(())
            }
            other => Err(MountError::config(
                node,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn refresh(
        &self,
        _was: &SceneNode,
        now: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        match now.kind.as_str() {
            // A track is a component that names an entity; re-reading its keys
            // where it stands would be a redraw, but a changed `target` is a
            // different node entirely. Mounting it again is always right and
            // cheap — a track owns nothing.
            "anim.track" => {
                let config = parse_config::<TrackConfig>(now)?;
                config.check(now)?;
                let _ = ctx;
                Ok(Refreshed::NeedsMount)
            }
            "anim.vector" => {
                let config = parse_config::<VectorConfig>(now)?;
                config.check(now)?;
                let _ = ctx;
                Ok(Refreshed::NeedsMount)
            }
            "anim.rotation" => {
                let config = parse_config::<RotationConfig>(now)?;
                config.check(now)?;
                let _ = ctx;
                Ok(Refreshed::NeedsMount)
            }
            "anim.morph" => {
                let config = parse_config::<MorphConfig>(now)?;
                config.check(now)?;
                let _ = ctx;
                Ok(Refreshed::NeedsMount)
            }
            "anim.fsm" => {
                let config = parse_config::<MachineConfig>(now)?;
                config.check(now)?;
                Ok(Refreshed::NeedsMount)
            }
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn build(&self, app: &mut App) {
        app.init_resource::<SceneClock>()
            .init_resource::<SceneFrame>()
            .add_systems(bevy::app::Update, move_along_the_clock);
    }
}

/// The entity in a model node's subtree that carries the `MorphWeights`,
/// if any.
///
/// bevy_gltf puts it on the glTF mesh's node, which is a descendant of the
/// model node — the same shape the animation player has, and the same reason
/// the walk goes down (see `model`'s `player_in_subtree`).
///
/// The walk stops at another model's asset root, as the player lookup does:
/// a `model.gltf` node may hold another model, and that child's slot carries
/// its own `WorldAssetRoot`. The first root on a path is this model's own
/// asset (the mesh is inside it), a second one belongs to the model nested in
/// this one.
fn morph_in_subtree(
    model: &Entity,
    children: &Query<&bevy::ecs::hierarchy::Children>,
    morphs: &Query<&bevy::mesh::morph::MorphWeights>,
    roots: &Query<(), With<WorldAssetRoot>>,
) -> Option<Entity> {
    // Each entry remembers whether the walk has already passed this model's
    // own asset root.
    let mut frontier: Vec<(Entity, bool)> = children
        .get(*model)
        .ok()?
        .iter()
        .copied()
        .map(|child| (child, false))
        .collect();
    while let Some((candidate, passed_root)) = frontier.pop() {
        if morphs.contains(candidate) {
            return Some(candidate);
        }
        let at_root = roots.contains(candidate);
        if at_root && passed_root {
            // Another model's asset root: do not descend into it.
            continue;
        }
        let next = passed_root || at_root;
        if let Ok(found) = children.get(candidate) {
            frontier.extend(found.iter().copied().map(|child| (child, next)));
        }
    }
    None
}

/// The three queries the tick reads. Named rather than written out: three
/// kinds do not own a transform, and spelling the exclusion list inline turns
/// a signature into a paragraph.
type NotATrackNode = (
    Without<Track>,
    Without<VectorTrack>,
    Without<RotationTrack>,
    Without<MorphTrack>,
);

/// Moves every track's target to where the clock says it stands.
///
/// The clock is the scene's own, not the wall's: a still of second three is the
/// picture of second three however long the renderer took to get there.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn move_along_the_clock(
    clock: Res<SceneClock>,
    frames: Res<SceneFrame>,
    // Four track kinds in one ParamSet: a named alias would need the query
    // lifetimes spelled out, and a second system is a second writer racing
    // this one. The parameter count is why the allow above names both lints.
    mut curves: ParamSet<(
        Query<&Track>,
        Query<&VectorTrack>,
        Query<&RotationTrack>,
        Query<&MorphTrack>,
    )>,
    machines: Query<&Machine>,
    nodes: Query<(&SceneNodeRef, Entity)>,
    // A node that carries any track kind owns no transform of its own: another
    // track must not be able to write it by naming it as its target.
    mut transforms: Query<&mut Transform, NotATrackNode>,
    // A model's own subtree: the `MorphWeights` and the mesh's target names
    // live down there, and a morph track reaches them by walking.
    children: Query<&bevy::ecs::hierarchy::Children>,
    // The writable and read-only halves of the same component would conflict as
    // two query parameters (B0001); the walk only asks whether an entity has
    // one, so the pair is a ParamSet and the walk borrows the read-only half.
    mut morphs: ParamSet<(
        Query<&bevy::mesh::morph::MorphWeights>,
        Query<&mut bevy::mesh::morph::MorphWeights>,
    )>,
    // Where each model's asset starts: the walk stops at another model's root,
    // so a nested model's mesh is never reached from outside.
    roots: Query<(), With<WorldAssetRoot>>,
    meshes: Option<Res<bevy::asset::Assets<bevy::mesh::Mesh>>>,
    mut commands: Commands,
) {
    if curves.p0().is_empty()
        && curves.p1().is_empty()
        && curves.p2().is_empty()
        && curves.p3().is_empty()
    {
        return;
    }
    // One machine per scene: a second one would make "which state are we in" a
    // question with two answers. The mount refuses that, so this reads the
    // first and does not care that there is only one.
    let states: std::collections::BTreeMap<String, f32> = machines
        .iter()
        .next()
        .map(|machine| machine.weights_at(clock.seconds))
        .unwrap_or_default();
    // The document's own names, once a frame: a scene is a few dozen nodes and
    // this is a map of them.
    let by_id: BTreeMap<&str, Entity> = nodes
        .iter()
        .map(|(reference, entity)| (reference.id.as_str(), entity))
        .collect();
    // One node may be moved on several axes by several tracks: the axes are
    // gathered first, so the writes do not depend on the order the query
    // happened to visit them in.
    // Every contribution to every axis, gathered before anything is written:
    // two tracks on one axis are a weighted mean, and a mean cannot be taken
    // one write at a time.
    let mut wanted: BTreeMap<(Entity, Property), AxisContributions> = BTreeMap::new();
    // Material wishes, gathered the same way and written after the loop.
    let mut material_wishes: Vec<(Entity, MaterialWish)> = Vec::new();
    for track in curves.p0().iter() {
        let Some(&target) = by_id.get(track.target.as_str()) else {
            // A target that unmounted (an edit removed it) leaves its track
            // with nothing to move; the write gate refuses such an edit, so
            // this is the frame between two states rather than a state.
            continue;
        };
        // A track that names a state plays only while that state is playing,
        // and partly while it is fading in or out.
        let by_state = match &track.state {
            None => 1.0,
            Some(name) => f64::from(states.get(name).copied().unwrap_or(0.0)),
        };
        let weight = track.weight * by_state;
        if weight <= 0.0 {
            continue;
        }
        let at = match track.clock {
            TrackClock::Scene => clock.seconds,
            TrackClock::Frame => frames.number,
        };
        let value = at_time_with(&track.keys, track.mode, track.interpolation, at);
        let slot = wanted.entry((target, track.property)).or_default();
        match track.axis {
            Axis::X => slot[0].push((value, weight)),
            Axis::Y => slot[1].push((value, weight)),
            Axis::Z => slot[2].push((value, weight)),
        }
    }
    // A vector track writes all three axes from one reading, so it contributes
    // one weight to each of them — the same weight, which is the whole point of
    // the type. (`blend` normalises, so the weight is a share of the mix rather
    // than a scale: the axes move together, and that is what one track buys.)
    for track in curves.p1().iter() {
        let Some(&target) = by_id.get(track.target.as_str()) else {
            continue;
        };
        let by_state = match &track.state {
            None => 1.0,
            Some(name) => f64::from(states.get(name).copied().unwrap_or(0.0)),
        };
        let weight = track.weight * by_state;
        if weight <= 0.0 {
            continue;
        }
        let at = match track.clock {
            TrackClock::Scene => clock.seconds,
            TrackClock::Frame => frames.number,
        };
        let [x, y, z] = track.value_at(at);
        let slot = wanted.entry((target, track.property)).or_default();
        slot[0].push((x, weight));
        slot[1].push((y, weight));
        slot[2].push((z, weight));
    }
    // A rotation is not three axes: several rotation tracks on one node are
    // slerped one after another, which is what three.js's PropertyMixer does in
    // its quaternion buffer. Component means would shorten the quaternion and
    // turn the picture by an angle nobody asked for.
    let mut rotation_wanted: BTreeMap<Entity, Vec<(Quaternion, f64)>> = BTreeMap::new();
    for track in curves.p2().iter() {
        let Some(&target) = by_id.get(track.target.as_str()) else {
            continue;
        };
        let by_state = match &track.state {
            None => 1.0,
            Some(name) => f64::from(states.get(name).copied().unwrap_or(0.0)),
        };
        let weight = track.weight * by_state;
        if weight <= 0.0 {
            continue;
        }
        let at = match track.clock {
            TrackClock::Scene => clock.seconds,
            TrackClock::Frame => frames.number,
        };
        rotation_wanted
            .entry(target)
            .or_default()
            .push((track.value_at(at), weight));
    }
    // A morph weight is one number on one mesh target: several tracks on one
    // target are blended by weight like any two scalars, and the answer is
    // written into the `MorphWeights` component bevy_gltf put on the mesh entity
    // — which is a DESCENDANT of the model node, the same subtree the animation
    // player lives in.
    let mut morph_wanted: BTreeMap<(Entity, String), Vec<(f64, f64)>> = BTreeMap::new();
    for track in curves.p3().iter() {
        let Some(&target) = by_id.get(track.target.as_str()) else {
            continue;
        };
        let by_state = match &track.state {
            None => 1.0,
            Some(name) => f64::from(states.get(name).copied().unwrap_or(0.0)),
        };
        let weight = track.weight * by_state;
        if weight <= 0.0 {
            continue;
        }
        let at = match track.clock {
            TrackClock::Scene => clock.seconds,
            TrackClock::Frame => frames.number,
        };
        let name = track
            .target_name
            .clone()
            .or_else(|| track.index.map(|index| format!("#{index}")))
            .unwrap_or_default();
        morph_wanted
            .entry((target, name))
            .or_default()
            .push((track.value_at(at), weight));
    }
    // Material wishes go to a separate component per node; the transform
    // loop below must not see them.
    for ((target, property), axes) in wanted.iter() {
        match property {
            Property::Tint => {
                let r = blend(&axes[0]);
                let g = blend(&axes[1]);
                let b = blend(&axes[2]);
                if r.is_some() || g.is_some() || b.is_some() {
                    material_wishes.push((
                        *target,
                        MaterialWish {
                            color: Some(bevy::color::LinearRgba::new(
                                r.unwrap_or(1.0) as f32,
                                g.unwrap_or(1.0) as f32,
                                b.unwrap_or(1.0) as f32,
                                1.0,
                            )),
                            opacity: None,
                        },
                    ));
                }
            }
            Property::Opacity => {
                if let Some(value) = blend(&axes[0]) {
                    material_wishes.push((
                        *target,
                        MaterialWish {
                            color: None,
                            opacity: Some(value as f32),
                        },
                    ));
                }
            }
            _ => {}
        }
    }
    let is_material = |property: &Property| matches!(property, Property::Tint | Property::Opacity);
    let transform_wanted: Vec<_> = wanted
        .into_iter()
        .filter(|((_, property), _)| !is_material(property))
        .collect();
    for ((target, property), axes) in transform_wanted {
        let Ok(mut transform) = transforms.get_mut(target) else {
            continue;
        };
        // An axis nobody had a weight for is left alone: zero weight is not a
        // value of zero.
        match property {
            Property::Position => {
                if let Some(value) = blend(&axes[0]) {
                    transform.translation.x = value as f32;
                }
                if let Some(value) = blend(&axes[1]) {
                    transform.translation.y = value as f32;
                }
                if let Some(value) = blend(&axes[2]) {
                    transform.translation.z = value as f32;
                }
            }
            Property::Rotation => {
                let (mut x, mut y, mut z) = transform.rotation.to_euler(bevy::math::EulerRot::XYZ);
                if let Some(value) = blend(&axes[0]) {
                    x = value as f32;
                }
                if let Some(value) = blend(&axes[1]) {
                    y = value as f32;
                }
                if let Some(value) = blend(&axes[2]) {
                    z = value as f32;
                }
                transform.rotation =
                    bevy::math::Quat::from_euler(bevy::math::EulerRot::XYZ, x, y, z);
            }
            Property::Scale => {
                if let Some(value) = blend(&axes[0]) {
                    transform.scale.x = value as f32;
                }
                if let Some(value) = blend(&axes[1]) {
                    transform.scale.y = value as f32;
                }
                if let Some(value) = blend(&axes[2]) {
                    transform.scale.z = value as f32;
                }
            }
            Property::Tint | Property::Opacity => {}
        }
    }
    // Rotations last: a node carries at most one orientation, so the slerped
    // answer overwrites whatever the Euler path would have written if a
    // document somehow had both (the mount refuses that, so this is the shape
    // of the write and not a policy).
    for (target, contributions) in rotation_wanted {
        let Ok(mut transform) = transforms.get_mut(target) else {
            continue;
        };
        if let Some(q) = blend_rotations(&contributions) {
            transform.rotation =
                bevy::math::Quat::from_xyzw(q[0] as f32, q[1] as f32, q[2] as f32, q[3] as f32);
        }
    }
    // Morph weights go onto the mesh entity bevy_gltf marked: a model node's
    // subtree carries the `MorphWeights`, and the target's name indexes it
    // through the mesh's own `morph_target_names` (or the document's index).
    // A write that cannot find its target is skipped, not guessed: a track
    // that names a morph target the file does not have is a document error
    // the mount could not see (the names come from the loaded mesh).
    if !morph_wanted.is_empty() {
        // A track addresses its target by name or by `#index`, and two tracks
        // on one target may use the two spellings. The ADDRESS is not the slot,
        // so each model's wishes are resolved against the mesh's names here,
        // where the mesh is in reach, and only then blended — gathering by the
        // resolved slot would need the mesh, which is found per model.
        //
        // (Measured before this: a name-addressed track and an index-addressed
        // one on the same target landed in two buckets, each blended alone, and
        // the last write won — the picture depended on document order.)
        let by_model: BTreeMap<Entity, Vec<(String, f64, f64)>> = {
            let mut by_model: BTreeMap<Entity, Vec<(String, f64, f64)>> = BTreeMap::new();
            for ((target, name), contributions) in morph_wanted.iter() {
                for (value, weight) in contributions {
                    by_model
                        .entry(*target)
                        .or_default()
                        .push((name.clone(), *value, *weight));
                }
            }
            by_model
        };
        for (model, wishes) in by_model {
            let Some(morph_entity) = morph_in_subtree(&model, &children, &morphs.p0(), &roots)
            else {
                continue;
            };
            // Bind the ParamSet borrow to a local: `morphs.p1()` returns a
            // fresh guard each call, and holding a reference into a temporary
            // would drop it at the end of the statement.
            let mut write_morphs = morphs.p1();
            let Ok(mut weights) = write_morphs.get_mut(morph_entity) else {
                continue;
            };
            // The names are the mesh's own — the ones bevy_gltf read from the
            // file's `extras.targetNames` — and the mesh handle is the one
            // `MorphWeights` was built with.
            let names: Vec<String> = meshes
                .as_deref()
                .and_then(|meshes| {
                    weights
                        .first_mesh()
                        .and_then(|handle| meshes.get(handle))
                        .and_then(|mesh| mesh.morph_target_names().map(<[String]>::to_vec))
                })
                .unwrap_or_default();
            let mut per_slot: BTreeMap<usize, Vec<(f64, f64)>> = BTreeMap::new();
            for wish in wishes {
                // A name first: a file may legitimately name a target `#0`,
                // and the index spelling would otherwise shadow it.
                let slot = names
                    .iter()
                    .position(|candidate| *candidate == wish.0)
                    .or_else(|| {
                        wish.0
                            .strip_prefix('#')
                            .and_then(|index| index.parse::<usize>().ok())
                    });
                let Some(slot) = slot else {
                    continue;
                };
                per_slot.entry(slot).or_default().push((wish.1, wish.2));
            }
            for (slot, contributions) in per_slot {
                let Some(value) = blend(&contributions) else {
                    continue;
                };
                if let Some(weight) = weights.weights_mut().get_mut(slot) {
                    *weight = value as f32;
                }
            }
        }
    }
    // Two tracks on one node (a tint and an opacity) are two wishes; fold them
    // into one component per node so the reader sees one coherent wish.
    let mut folded: BTreeMap<Entity, MaterialWish> = BTreeMap::new();
    for (entity, wish) in material_wishes {
        let entry = folded.entry(entity).or_insert(MaterialWish {
            color: None,
            opacity: None,
        });
        if wish.color.is_some() {
            entry.color = wish.color;
        }
        if wish.opacity.is_some() {
            entry.opacity = wish.opacity;
        }
    }
    for (entity, wish) in folded {
        commands.entity(entity).insert(wish);
    }
}

/// The value each `(target, axis)` pair blends to at `seconds`, without running
/// a system: two tracks on one axis are a **weighted mean**, not a race.
///
/// What this models, and what it does not: it models the **gathering and the
/// mean**. Every track it is given counts at weight one — the `weight` a track
/// declares and the `state` its machine gates it by are not part of its
/// signature, so a test written against this helper exercises the gather and the
/// blend but says nothing about weighting or about the FSM. (The earlier doc
/// said "exactly as the system does it", which was more than it does — a delta
/// review caught the claim.)
pub fn wanted_at(
    tracks: &[(String, Axis, Vec<[f64; 2]>, Mode)],
    seconds: f64,
) -> BTreeMap<String, f64> {
    wanted_with_interpolation(tracks, seconds, Interpolation::Linear)
}

/// [`wanted_at`] with the curve a track actually asks for.
///
/// The plain helper reads every track linearly because that was the only curve
/// when it was written; a caller that asks about a smooth or discrete track has
/// to say so here, or it is measuring a different track from the one the
/// document describes.
pub fn wanted_with_interpolation(
    tracks: &[(String, Axis, Vec<[f64; 2]>, Mode)],
    seconds: f64,
    interpolation: Interpolation,
) -> BTreeMap<String, f64> {
    // Gathered per (target, axis) and blended, because two tracks on one axis
    // are a mean and not a race. A helper that answered "the last one wins"
    // would be a second model of the system, and a wrong one.
    let mut gathered: BTreeMap<String, Vec<(f64, f64)>> = BTreeMap::new();
    for (target, axis, keys, mode) in tracks {
        gathered
            .entry(format!("{target}:{axis:?}"))
            .or_default()
            .push((at_time_with(keys, *mode, interpolation, seconds), 1.0));
    }
    gathered
        .into_iter()
        .filter_map(|(key, values)| blend(&values).map(|value| (key, value)))
        .collect()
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

    use bevy::ecs::hierarchy::ChildSpawner;
    use midori_plugin::{
        MountCtx, PluginRegistry, SceneDocument, SceneMount, ScenePlugin, bundled_manifest,
        mount_nodes,
    };

    /// A plugin of this test's own that owns a kind to move: the animation
    /// plugin has to be testable without another official plugin (plugins do
    /// not depend on each other).
    struct Blocks {
        manifest: PluginManifest,
    }

    impl ScenePlugin for Blocks {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }

        fn mount(&self, _node: &SceneNode, _ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
            Ok(())
        }
    }

    const BLOCKS: &str = "id = \"blocks\"\nversion = \"0.1.0\"\nprovider = \"test\"\nform = \"scene.native\"\n\
[[scene.kinds]]\nkind = \"block.thing\"\nsummary = \"A thing.\"\n";

    fn registry() -> PluginRegistry {
        let mut registry = PluginRegistry::empty();
        registry.register(AnimPlugin::new()).unwrap();
        registry
            .register(Blocks {
                manifest: bundled_manifest(BLOCKS),
            })
            .unwrap();
        registry
    }

    fn scene(text: &str) -> SceneDocument {
        SceneDocument::parse(text).unwrap()
    }

    fn one_node(config: &str) -> SceneDocument {
        scene(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"track\"\nkind = \"anim.track\"\n[nodes.config]\n{config}\n"
        ))
    }

    /// Mounts a document and returns the world, the mount, and the entity the
    /// animation system would move.
    fn mounted(text: &SceneDocument) -> (bevy::ecs::world::World, SceneMount) {
        let registry = registry();
        let mut world = bevy::ecs::world::World::new();
        let top = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, top);
            mount_nodes(&mut spawner, &text.nodes, &registry)
        };
        (world, mount)
    }

    #[test]
    fn the_tracks_move_along_the_scene_clock_and_no_other() {
        // The same shape as the audio and physics mechanism tests: a system that
        // read the wall would agree with itself on an idle machine and disagree
        // on a busy one, and every still would come out at a different moment.
        // The function is found by matching its braces, and its comments are
        // stripped — a raw string or a prose comment must not decide this.
        let source = include_str!("lib.rs");
        let system = strip_comments(function_text(source, "fn move_along_the_clock("));
        for forbidden in ["Instant::", "SystemTime", "elapsed()", "Res<Time>", "Time>"] {
            assert!(
                !system.contains(forbidden),
                "the animation system named `{forbidden}`: the scene's clock is the only time"
            );
        }
        assert!(
            system.contains("clock.seconds"),
            "the tracks are evaluated at the scene's own clock"
        );
    }

    /// A function's text with its line comments removed.
    fn strip_comments(text: &str) -> String {
        text.lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// One function's own text: from its signature to the brace that closes its
    /// body, counted rather than searched for.
    fn function_text<'a>(source: &'a str, signature: &str) -> &'a str {
        let Some(start) = source.find(signature) else {
            panic!("`{signature}` is not in the file");
        };
        let Some(open) = source[start..].find('{').map(|at| start + at) else {
            panic!("`{signature}` has no body");
        };
        let mut depth = 0usize;
        for (at, character) in source[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return &source[start..=open + at];
                    }
                }
                _ => {}
            }
        }
        panic!("`{signature}`'s body is not closed");
    }

    #[test]
    fn a_track_with_a_state_plays_only_in_it_and_blends_across_the_switch() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n[nodes.transform]\nx = 0.0\n\n[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\nfade = 1.0\nkeys = [[\"walk\", 0.0], [\"run\", 2.0]]\n\n[[nodes]]\nid = \"w\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\nstate = \"walk\"\n\n[[nodes]]\nid = \"r\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"x\"\nkeys = [[0.0, 10.0]]\nstate = \"run\"\n",
        );
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        assert_eq!(mount.nodes.len(), 4, "a cube, a machine and two tracks");
        let machine = world.get::<Machine>(mount.nodes["gait"]).unwrap().clone();
        // The blend the system would write, at three moments of the fade.
        let at = |t: f64| {
            let states = machine.weights_at(t);
            let walk = states.get("walk").copied().unwrap_or(0.0) as f64;
            let run = states.get("run").copied().unwrap_or(0.0) as f64;
            blend(&[(0.0, walk), (10.0, run)])
        };
        assert_eq!(at(1.0), Some(0.0), "walking");
        assert_eq!(at(2.0), Some(0.0), "at the key the fade has just begun");
        assert!(
            (at(2.5).unwrap() - 5.0).abs() < 1e-6,
            "half way: {:?}",
            at(2.5)
        );
        assert!(
            (at(3.0).unwrap() - 10.0).abs() < 1e-6,
            "running: {:?}",
            at(3.0)
        );
        // And a track with no state plays whatever the machine does.
        assert_eq!(
            blend(&[(4.0, 1.0), (0.0, machine.weights_at(1.0)["walk"] as f64)]),
            Some(2.0),
            "a stateless track at full weight and a walking one blend to the mean"
        );
    }

    #[test]
    fn a_track_naming_a_state_no_machine_has_is_refused_and_says_why() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n[[nodes]]\nid = \"w\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\nkeys = [[0.0, 0.0]]\nstate = \"walk\"\n",
        );
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("write the `anim.fsm` above the tracks"),
            "{message}"
        );
        // A state the machine does have is fine, and so is a bad weight.
        for (config, expected) in [
            (
                "target = \"cube\"\nkeys = [[0.0, 0.0]]\nweight = -1.0",
                "a weight is zero or more",
            ),
            (
                "target = \"cube\"\nkeys = [[0.0, 0.0]]\nweight = nan",
                "a weight is zero or more",
            ),
            (
                "target = \"cube\"\nkeys = [[0.0, 0.0]]\nstate = \"\"",
                "a state has a name",
            ),
        ] {
            let parsed = one_node(config);
            let (_, mount) = mounted(&parsed);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            assert!(
                mount.issues[0].to_string().contains(expected),
                "{config}: {}",
                mount.issues[0]
            );
        }
    }

    #[test]
    fn a_second_machine_is_refused_because_two_answers_are_not_an_answer() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n[[nodes]]\nid = \"one\"\nkind = \"anim.fsm\"\n[nodes.config]\nkeys = [[\"walk\", 0.0]]\n\n[[nodes]]\nid = \"two\"\nkind = \"anim.fsm\"\n[nodes.config]\nkeys = [[\"run\", 0.0]]\n",
        );
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("this one is the second"), "{message}");
        assert_eq!(
            mount.issues[0].node_id(),
            "two",
            "the refusal names the node"
        );
        // And a scene with one machine still mounts, so the refusal is a line
        // and not a wall.
        let one = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n[[nodes]]\nid = \"one\"\nkind = \"anim.fsm\"\n[nodes.config]\nkeys = [[\"walk\", 0.0]]\n",
        );
        let (_, mount) = mounted(&one);
        assert!(mount.is_clean(), "{:?}", mount.issues);
    }

    #[test]
    fn what_a_machine_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            ("keys = []", "at least one state"),
            ("keys = [[\"walk\", 2.0], [\"run\", 1.0]]", "out of order"),
            ("keys = [[\"\", 0.0]]", "every state needs a name"),
            (
                "keys = [[\"walk\", 0.0]]\nfade = -1.0",
                "a fade is zero or more",
            ),
            (
                "keys = [[\"walk\", 0.0]]\nfade = nan",
                "a fade is zero or more",
            ),
            ("fade = 0.5", "missing field `keys`"),
        ] {
            let text = scene(&format!(
                "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\n{config}\n"
            ));
            let (_, mount) = mounted(&text);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            assert!(
                mount.issues[0].to_string().contains(expected),
                "{config}: {}",
                mount.issues[0]
            );
        }
    }

    #[test]
    fn a_track_moves_the_node_it_names_and_leaves_the_others_alone() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n[nodes.transform]\nx = -1.5\n\n[[nodes]]\nid = \"still\"\nkind = \"block.thing\"\n[nodes.transform]\nx = 4.0\n\n[[nodes]]\nid = \"track\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"x\"\nkeys = [[0.0, -1.5], [2.0, 1.5]]\n",
        );
        let (mut world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        assert_eq!(mount.nodes.len(), 3, "two things and one track");
        let cube = mount.nodes["cube"];
        let still = mount.nodes["still"];

        // The track knows the name; the clock decides the value.
        let track = world.get::<Track>(mount.nodes["track"]).unwrap().clone();
        assert_eq!(track.target, "cube");
        world.insert_resource(SceneClock::at(1.0));
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(1.0))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        // The app is a world of its own, so the entities are rebuilt in it the
        // way the dispatcher would: a target with a transform, a node to leave
        // alone, and the track.
        let cube_in_app = app
            .world_mut()
            .spawn((
                Transform::from_xyz(-1.5, 0.0, 0.0),
                SceneNodeRef {
                    id: "cube".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        let still_in_app = app
            .world_mut()
            .spawn((
                Transform::from_xyz(4.0, 0.0, 0.0),
                SceneNodeRef {
                    id: "still".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        app.world_mut().spawn(Track {
            target: "cube".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, -1.5], [2.0, 1.5]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let world = app.world();
        // Halfway between the keys: the cube is at zero, and the other node has
        // not been touched.
        assert_eq!(
            world.get::<Transform>(cube_in_app).unwrap().translation.x,
            0.0
        );
        assert_eq!(
            world.get::<Transform>(still_in_app).unwrap().translation.x,
            4.0
        );
        // And the clock moves it on.
        app.world_mut().insert_resource(SceneClock::at(2.0));
        app.update();
        assert_eq!(
            app.world()
                .get::<Transform>(cube_in_app)
                .unwrap()
                .translation
                .x,
            1.5
        );
        let _ = (cube, still);
    }

    #[test]
    fn a_scalar_document_with_too_many_keys_is_refused() {
        // The same memory guard on the scalar kind: deleting it accepts a
        // document that would allocate whatever it asked for. Measured: that
        // guard had no test on either kind before this PR's vector lane found
        // the vector half; the scalar half followed it.
        let mut config = String::from("target = \"cube\"\nkeys = [");
        for index in 0..4_097 {
            if index > 0 {
                config.push_str(", ");
            }
            config.push_str(&format!("[{index}.0, 0.0]"));
        }
        config.push(']');
        let parsed = scene(&format!(
            concat!(
                "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n",
                "[[nodes]]\nid = \"track\"\nkind = \"anim.track\"\n[nodes.config]\n{}\n",
            ),
            config
        ));
        let (_, mount) = mounted(&parsed);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("at most 4096"), "{message}");
    }
    #[test]
    fn the_scalar_wires_are_read_from_the_document_not_from_the_defaults() {
        // The same three wires the vector arm pins, for the scalar kind: a
        // mount that stopped forwarding `mode`, `weight` or `state` left every
        // test green (measured by the mutation lane on the vector side, and
        // the scalar arm had the same shape from before this PR).
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
            "[[nodes]]\nid = \"sway\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"cube\"\naxis = \"x\"\nmode = \"ping-pong\"\n",
            "weight = 0.25\nstate = \"walk\"\nkeys = [[0.0, 0.0], [1.0, 1.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<Track>(mount.nodes["sway"]).unwrap();
        assert_eq!(
            track.mode,
            Mode::PingPong,
            "mode is the document's, not the default"
        );
        assert_eq!(track.weight, 0.25, "weight is the document's, not 1.0");
        assert_eq!(track.state.as_deref(), Some("walk"));
    }
    #[test]
    fn the_document_selects_the_interpolation_and_the_tick_reads_it() {
        // Two wires carry the field and neither is visible from `at_time_with`:
        // the document's value has to reach the `Track` component at mount, and
        // the tick system has to hand it on instead of assuming Linear. Both
        // were mutated back to `Interpolation::Linear` and **every other test
        // stayed green** — the suite exercised the curve, never the wiring. So
        // this test names both ends: the component the mount built, and the
        // transform the tick wrote.
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n[[nodes]]\nid = \"ease\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"x\"\ninterpolation = \"smooth\"\nkeys = [[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]]\n",
        );
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        // The mount end: the document said smooth and the component says so.
        let track = world.get::<Track>(mount.nodes["ease"]).unwrap();
        assert_eq!(
            track.interpolation,
            Interpolation::Smooth,
            "the document's `interpolation` has to reach the Track component"
        );
        // The tick end: the system writes what the smooth curve says, which at
        // 0.25 s is 1.2109375 (three.js's own number) and NOT the linear 2.5.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.25))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let cube = app
            .world_mut()
            .spawn((
                Transform::from_xyz(0.0, 0.0, 0.0),
                SceneNodeRef {
                    id: "cube".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        app.world_mut().spawn(Track {
            target: "cube".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: track.interpolation,
            keys: track.keys.clone(),
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let written = app.world().get::<Transform>(cube).unwrap().translation.x;
        assert!(
            (written - 1.210_937_5).abs() < 1e-6,
            "the tick wrote {written} at 0.25 s: the smooth curve says 1.2109375 and \
             the linear one says 2.5, so a tick that ignored the field lands on the \
             latter"
        );
    }

    #[test]
    fn the_document_selects_transform_property_and_frame_clock() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n\n[[nodes]]\nid = \"turn\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\nproperty = \"rotation\"\nclock = \"frame\"\naxis = \"y\"\nkeys = [[0.0, 0.0], [120.0, 1.2]]\n\n[[nodes]]\nid = \"move\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\nkeys = [[0.0, 0.0]]\n",
        );
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let turn = world.get::<Track>(mount.nodes["turn"]).unwrap();
        assert_eq!(turn.property, Property::Rotation);
        assert_eq!(turn.clock, TrackClock::Frame);
        assert_eq!(turn.axis, Axis::Y);
        let default = world.get::<Track>(mount.nodes["move"]).unwrap();
        assert_eq!(default.property, Property::Position);
        assert_eq!(default.clock, TrackClock::Scene);
        assert_eq!(SceneFrame::at_seconds(2.0, 60.0).number, 120.0);
        assert_eq!(SceneFrame::at_seconds(2.0, 30.0).number, 60.0);
    }

    #[test]
    fn rotation_and_scale_tracks_can_read_frames_instead_of_seconds() {
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(999.0))
            .insert_resource(SceneFrame::at(60.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let target = app
            .world_mut()
            .spawn((
                Transform::from_xyz(1.0, 2.0, 3.0).with_scale(bevy::math::Vec3::splat(2.0)),
                SceneNodeRef {
                    id: "cube".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        for (axis, finish) in [(Axis::X, 0.6), (Axis::Y, 1.2)] {
            app.world_mut().spawn(Track {
                target: "cube".into(),
                property: Property::Rotation,
                clock: TrackClock::Frame,
                axis,
                interpolation: Interpolation::Linear,
                keys: vec![[0.0, 0.0], [120.0, finish]],
                mode: Mode::Once,
                weight: 1.0,
                state: None,
            });
        }
        app.world_mut().spawn(Track {
            target: "cube".into(),
            property: Property::Scale,
            clock: TrackClock::Frame,
            axis: Axis::Z,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 2.0], [120.0, 4.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let transform = app.world().get::<Transform>(target).unwrap();
        let (rx, ry, rz) = transform.rotation.to_euler(bevy::math::EulerRot::XYZ);
        assert!((rx - 0.3).abs() < 1e-6, "frame 60, not second 999: {rx}");
        assert!((ry - 0.6).abs() < 1e-6, "frame 60, not second 999: {ry}");
        assert!(rz.abs() < 1e-6, "an unkeyed axis is preserved: {rz}");
        assert_eq!(transform.translation, bevy::math::Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(transform.scale, bevy::math::Vec3::new(2.0, 2.0, 3.0));

        app.world_mut().insert_resource(SceneFrame::at(30.0));
        app.update();
        let transform = app.world().get::<Transform>(target).unwrap();
        let (rx, ry, _) = transform.rotation.to_euler(bevy::math::EulerRot::XYZ);
        assert!(
            (rx - 0.15).abs() < 1e-6,
            "the frame advanced backwards: {rx}"
        );
        assert!(
            (ry - 0.3).abs() < 1e-6,
            "the frame advanced backwards: {ry}"
        );
        assert_eq!(transform.scale.z, 2.5);
    }

    #[test]
    fn a_track_follows_its_target_when_the_target_is_mounted_again() {
        // A track names its target by the document's id, not by an entity: an
        // edit that remounts the node (a new asset, a changed kind) gives it a
        // new entity, and a track that had kept the old one would move
        // something nobody can see.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(1.0))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let reference = |id: &str| SceneNodeRef {
            id: id.to_owned(),
            kind: "block.thing".into(),
            plugin: "blocks".into(),
        };
        let first = app
            .world_mut()
            .spawn((Transform::from_xyz(-1.5, 0.0, 0.0), reference("cube")))
            .id();
        app.world_mut().spawn(Track {
            target: "cube".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [2.0, 4.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        assert_eq!(
            app.world().get::<Transform>(first).unwrap().translation.x,
            2.0
        );
        // The node is mounted again: a new entity, the same id.
        app.world_mut().entity_mut(first).despawn();
        let second = app
            .world_mut()
            .spawn((Transform::from_xyz(-1.5, 0.0, 0.0), reference("cube")))
            .id();
        app.update();
        assert_eq!(
            app.world().get::<Transform>(second).unwrap().translation.x,
            2.0,
            "the track moved the node that is there now"
        );
    }

    #[test]
    fn a_track_written_above_its_target_is_refused_and_says_why() {
        // The dispatcher mounts in document order, so a track that names a node
        // below it has nothing to move yet — and a scene is a document whose
        // order is readable, so it is refused by name instead of doing nothing.
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"track\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\nkeys = [[0.0, 0.0]]\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n",
        );
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("write the track after the node it moves"),
            "{message}"
        );
        // And a target the document never names is the same refusal.
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"track\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"nobody\"\nkeys = [[0.0, 0.0]]\n",
        );
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        assert!(mount.issues[0].to_string().contains("not mounted yet"));
    }

    #[test]
    fn what_a_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            ("target = \"cube\"\nkeys = []", "at least one keyframe"),
            (
                "target = \"cube\"\nkeys = [[1.0, 0.0], [0.0, 1.0]]",
                "out of order",
            ),
            ("target = \"cube\"\nkeys = [[0.0, nan]]", "finite"),
            (
                "target = \"\"\nkeys = [[0.0, 0.0]]",
                "whose transform moves",
            ),
            (
                "target = \"track\"\nkeys = [[0.0, 0.0]]",
                "cannot move itself",
            ),
            ("keys = [[0.0, 0.0]]", "missing field `target`"),
            (
                "target = \"cube\"\nkeys = [[0.0, 0.0]]\ninterpolation = \"bezier\"",
                "unknown variant `bezier`",
            ),
        ] {
            let parsed = one_node(config);
            let (_, mount) = mounted(&parsed);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{config}: {message}");
        }
    }

    #[test]
    fn the_wanted_helper_can_ask_about_the_curve_the_document_asks_for() {
        // `wanted_at` reads every track linearly, which was the only curve when
        // it was written. A caller asking about a smooth track has to use the
        // sibling, or it is measuring a different track from the one the
        // document describes — and nothing in the suite could tell the
        // difference: the mutation lane put `Interpolation::Linear` back into
        // the sibling and every test stayed green, because only `wanted_at`
        // was ever called.
        let tracks = vec![(
            "cube".to_owned(),
            Axis::X,
            vec![[0.0, 0.0], [1.0, 10.0], [3.0, 20.0]],
            Mode::Once,
        )];
        // three.js's own numbers for these keys: 1.2109375 eased, 2.5 straight.
        let eased = wanted_with_interpolation(&tracks, 0.25, Interpolation::Smooth);
        let straight = wanted_with_interpolation(&tracks, 0.25, Interpolation::Linear);
        assert!(
            (eased["cube:X"] - 1.210_937_5).abs() < 1e-6,
            "the helper read {} where the spline says 1.2109375",
            eased["cube:X"]
        );
        assert!(
            (straight["cube:X"] - 2.5).abs() < 1e-6,
            "the linear reading is 2.5, not {}",
            straight["cube:X"]
        );
        assert!(
            (eased["cube:X"] - straight["cube:X"]).abs() > 1.0,
            "the two curves have to disagree here, or the helper cannot tell them apart"
        );
        // And the plain helper stays linear, which is what its callers expect.
        let plain = wanted_at(&tracks, 0.25);
        assert_eq!(plain["cube:X"], straight["cube:X"]);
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

    #[test]
    fn a_vector_track_writes_all_three_axes_from_one_reading() {
        // The reason the type exists: one weight for the whole triple. Two
        // scalar tracks would carry two independent weights, and the axes of a
        // pose would then take different shares of the mix.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let cube = app
            .world_mut()
            .spawn((
                Transform::from_xyz(9.0, 9.0, 9.0),
                SceneNodeRef {
                    id: "probe".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        // The vector at weight 0.5 beside the scalar at weight 1. `blend`
        // normalises, so what half a weight buys is a share of the mean — the
        // axis the vector owns is pulled towards the scalar's value by the
        // scalar's larger share, not halved.
        let mut track = vector_track(Interpolation::Linear, Mode::Once);
        track.weight = 0.5;
        // A scalar track on the same node at full weight: the two are a
        // weighted mean per axis, so y is the mean of the vector's 5 at half
        // weight and the scalar's 20 at full weight.
        app.world_mut().spawn(track);
        app.world_mut().spawn(Track {
            target: "probe".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::Y,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 20.0], [1.0, 20.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let transform = app.world().get::<Transform>(cube).unwrap();
        // x and z: the vector alone — a lone contributor's share is everything,
        // whatever its weight says.
        assert!(
            (transform.translation.x - 2.5).abs() < 1e-5,
            "x is {}",
            transform.translation.x
        );
        let want = (5.0 * 0.5 + 20.0) / 1.5;
        assert!(
            (transform.translation.y - want).abs() < 1e-5,
            "y is {} where the weights say {want}",
            transform.translation.y
        );
        assert!(
            (transform.translation.z - 7.5).abs() < 1e-5,
            "z is {}",
            transform.translation.z
        );
    }

    #[test]
    fn a_document_spells_a_vector_track_and_it_mounts() {
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"sweep\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\ninterpolation = \"smooth\"\n",
            "keys = [[0.0, -1.5, 0.0, 0.0], [2.0, 1.5, 1.0, 0.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<VectorTrack>(mount.nodes["sweep"]).unwrap();
        assert_eq!(track.target, "probe");
        assert_eq!(track.property, Property::Position);
        assert_eq!(track.interpolation, Interpolation::Smooth);
        assert_eq!(track.keys[0], [0.0, -1.5, 0.0, 0.0]);
        assert_eq!(track.keys[1], [2.0, 1.5, 1.0, 0.0]);
        assert_eq!(track.mode, Mode::Once);
        assert_eq!(track.weight, 1.0);
    }

    #[test]
    fn a_vector_document_with_too_many_keys_is_refused() {
        // The cap is a memory guard (4096 keys per track): deleting it accepts
        // a document that would allocate whatever it asked for. This pins the
        // vector kind's copy of the guard; the scalar kind's is the test above.
        let mut config = String::from("target = \"probe\"\nkeys = [");
        for index in 0..4_097 {
            if index > 0 {
                config.push_str(", ");
            }
            config.push_str(&format!("[{index}.0, 0.0, 0.0, 0.0]"));
        }
        config.push(']');
        let parsed = scene(&format!(
            concat!(
                "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
                "[[nodes]]\nid = \"vector\"\nkind = \"anim.vector\"\n[nodes.config]\n{}\n",
            ),
            config
        ));
        let (_, mount) = mounted(&parsed);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("at most 4096"), "{message}");
    }

    #[test]
    fn a_vector_before_a_scalar_on_different_properties_does_not_clash() {
        // The other arm's negative half. The scalar arm is the one that runs
        // when a vector is already mounted, and its `property` condition is
        // what lets a vector on scale sit beside a scalar on position — the
        // mutation lane showed that condition had no test on that side:
        // deleting it left every assertion green while this document became
        // an illegal one.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"growth\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\nkeys = [[0.0, 1.0, 1.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"movement\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"position\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert!(
            mount.is_clean(),
            "a vector on scale beside a scalar on position is legal: {:?}",
            mount.issues
        );
    }
    #[test]
    fn the_vector_wires_are_read_from_the_document_not_from_the_defaults() {
        // Every field falls back to its default in serde, so a mount that
        // stopped forwarding one would still compile and still mount — the
        // lane measured exactly that: dropping `mode`, `weight` or `state`
        // left every test green because the only document this suite parsed
        // spelled none of them. This document spells all three at non-default
        // values.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
            "[[nodes]]\nid = \"sweep\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\nclock = \"frame\"\n",
            "interpolation = \"discrete\"\nmode = \"ping-pong\"\nweight = 0.25\n",
            "state = \"walk\"\nkeys = [[0.0, 1.0, 2.0, 3.0], [2.0, 4.0, 5.0, 6.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<VectorTrack>(mount.nodes["sweep"]).unwrap();
        assert_eq!(track.property, Property::Scale);
        assert_eq!(track.clock, TrackClock::Frame);
        assert_eq!(track.interpolation, Interpolation::Discrete);
        assert_eq!(
            track.mode,
            Mode::PingPong,
            "mode is the document's, not the default"
        );
        assert_eq!(track.weight, 0.25, "weight is the document's, not 1.0");
        assert_eq!(track.state.as_deref(), Some("walk"));
    }

    #[test]
    fn a_vector_written_above_its_target_is_refused_like_a_scalar_one() {
        // The shape `a_track_written_above_its_target_is_refused_and_says_why`
        // pins for the scalar kind, for the vector kind: mounting order is a
        // document fact, and a track that silently never moves anything has to
        // say so instead.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n",
            "[[nodes]]\nid = \"sweep\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("write the track after the node it moves"),
            "{message}"
        );
    }

    #[test]
    fn two_vector_tracks_on_two_properties_of_one_node_both_apply() {
        // The collision refusal is about ONE property, not about the node: a
        // vector moving position and another moving scale are not two answers
        // for the same question.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"move\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"position\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"grow\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\nkeys = [[0.0, 1.0, 1.0, 1.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
    }

    #[test]
    fn two_vector_tracks_on_one_property_are_a_weighted_mean_not_a_second_answer() {
        // Two vectors on one property are NOT refused: unlike a scalar beside
        // a vector, two vectors answer the same question in the same shape and
        // blend by weight like any two tracks. The tick test below checks the
        // mean is built from all three axes of each.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let cube = app
            .world_mut()
            .spawn((
                Transform::from_xyz(9.0, 9.0, 9.0),
                SceneNodeRef {
                    id: "probe".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        // One reads (2.5, 5.0, 7.5) at 0.5 s, the other (0, 0, 0), at weights
        // 1 and 3: the mean is a quarter of the first.
        let mut first = vector_track(Interpolation::Linear, Mode::Once);
        first.weight = 1.0;
        let mut second = vector_track(Interpolation::Linear, Mode::Once);
        second.weight = 3.0;
        second.keys = vec![
            [0.0, 0.0, 0.0, 0.0],
            [1.0, 0.0, 0.0, 0.0],
            [3.0, 0.0, 0.0, 0.0],
        ];
        app.world_mut().spawn(first);
        app.world_mut().spawn(second);
        app.update();
        let transform = app.world().get::<Transform>(cube).unwrap();
        for (axis, got, want) in [
            ("x", transform.translation.x, 2.5 / 4.0),
            ("y", transform.translation.y, 5.0 / 4.0),
            ("z", transform.translation.z, 7.5 / 4.0),
        ] {
            assert!(
                (got - want).abs() < 1e-5,
                "{axis} is {got}: two vectors at weights 1 and 3 mean a quarter of the first"
            );
        }
    }

    #[test]
    fn a_vector_naming_a_state_plays_only_in_it() {
        // The state wire, end to end: a machine with two states, a vector held
        // in `walk` and a second one in `run` — at 0 s the first is at full
        // strength, at 3 s the second is, and half way through the fade both
        // are half.
        let make = |at: f64| {
            let mut app = bevy::app::App::new();
            app.insert_resource(SceneClock::at(at))
                .insert_resource(SceneFrame::at(0.0))
                .add_systems(bevy::app::Update, move_along_the_clock);
            let cube = app
                .world_mut()
                .spawn((
                    Transform::from_xyz(9.0, 9.0, 9.0),
                    SceneNodeRef {
                        id: "probe".into(),
                        kind: "block.thing".into(),
                        plugin: "blocks".into(),
                    },
                ))
                .id();
            app.world_mut().spawn(Machine {
                keys: vec![("walk".into(), 0.0), ("run".into(), 2.0)],
                fade: 1.0,
            });
            let mut walk = vector_track(Interpolation::Linear, Mode::Once);
            walk.keys = vec![[0.0, 1.0, 0.0, 0.0], [1.0, 1.0, 0.0, 0.0]];
            walk.state = Some("walk".into());
            let mut run = vector_track(Interpolation::Linear, Mode::Once);
            run.keys = vec![[0.0, 0.0, 4.0, 0.0], [1.0, 0.0, 4.0, 0.0]];
            run.state = Some("run".into());
            app.world_mut().spawn(walk);
            app.world_mut().spawn(run);
            app.update();
            let t = app.world().get::<Transform>(cube).unwrap();
            (t.translation.x, t.translation.y)
        };
        let (x, y) = make(0.0);
        assert!(
            (x - 1.0).abs() < 1e-5 && y.abs() < 1e-5,
            "at 0 s walking: {x}, {y}"
        );
        let (x, y) = make(3.0);
        assert!(
            x.abs() < 1e-5 && (y - 4.0).abs() < 1e-5,
            "at 3 s running: {x}, {y}"
        );
        // Mid-fade the two states are at half each: the walk track says x=1
        // and the run track says y=4, and each is read at half a share — so
        // the mean is half of each, which is what a cross-fade is.
        let (x, y) = make(2.5);
        assert!((x - 0.5).abs() < 1e-5, "x half way into the fade: {x}");
        assert!((y - 2.0).abs() < 1e-5, "y half way into the fade: {y}");
    }
    #[test]
    fn a_track_naming_another_track_as_its_target_writes_nothing() {
        // Track nodes carry a Transform like every mounted world node, so a
        // track whose target is another track's id would write to it — a
        // track quietly moving a track's own transform is a bug nobody would
        // find by reading the scene. Both kinds are excluded from the
        // transform query; the mutation lane showed that exclusion had no
        // test, so reverting it left every assertion green.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        // The victim: a vector track entity, given a transform to see whether
        // anything writes it.
        let victim = app
            .world_mut()
            .spawn((
                Transform::from_xyz(7.0, 7.0, 7.0),
                SceneNodeRef {
                    id: "hopping".into(),
                    kind: "anim.vector".into(),
                    plugin: "midori-anim".into(),
                },
                vector_track(Interpolation::Linear, Mode::Once),
            ))
            .id();
        // A scalar track that names it.
        app.world_mut().spawn(Track {
            target: "hopping".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [1.0, 100.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let transform = app.world().get::<Transform>(victim).unwrap();
        assert_eq!(
            transform.translation.x, 7.0,
            "a track entity has to keep the transform the dispatcher set"
        );
    }
    #[test]
    fn a_scalar_and_a_vector_on_different_properties_do_not_clash() {
        // The refusal is about ONE property, not about the node: a scalar
        // moving position and a vector moving scale are two answers to two
        // different questions. This is the vector arm's half (a vector mounted
        // after the scalar); the scalar arm's half — which runs when the
        // vector comes first — is `a_vector_before_a_scalar_on_different_
        // properties_does_not_clash` above. Both are needed: a check that lost
        // its property condition in one arm passed every test until each arm
        // had its own negative case.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"movement\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"position\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"growth\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\nkeys = [[0.0, 1.0, 1.0, 1.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert!(
            mount.is_clean(),
            "different properties may both animate: {:?}",
            mount.issues
        );
        // The mirror: same property IS the collision, whichever kind comes
        // second. Both directions are covered by the two tests around this
        // one; what this adds is the negative half that makes a dropped
        // property condition fail.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"movement\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"growth\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"scale\"\nkeys = [[0.0, 1.0, 1.0, 1.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(
            mount.issues.len(),
            1,
            "same property is the collision: {:?}",
            mount.issues
        );
    }
    #[test]
    fn a_vector_track_beside_a_scalar_one_on_the_same_property_is_refused() {
        // Two answers for one property is not an answer: refused by name
        // rather than resolved by document order.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"scalar\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"vector\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("already has an `anim.track`"), "{message}");
    }

    #[test]
    fn a_scalar_track_below_a_vector_one_is_refused_too() {
        // The collision has two orders and the dispatcher mounts one node at a
        // time, so whichever arrives second is the only one that can see the
        // first. A check written on one side alone lets the other order
        // through — measured on the first cut of this kind: `validate` said 0
        // issue(s) for the vector-first order and the tick blended the two
        // into a pose neither asked for.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"vector\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"scalar\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("already has an `anim.vector`") || message.contains("anim.rotation"),
            "{message}"
        );
        // And the other order still refuses, so the pair is symmetric.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"scalar\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"vector\"\nkind = \"anim.vector\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("already has an `anim.track`"), "{message}");
    }
    #[test]
    fn what_a_vector_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            ("target = \"probe\"\nkeys = []", "at least one keyframe"),
            (
                "target = \"probe\"\nkeys = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 1.0, 1.0]]",
                "out of order",
            ),
            (
                "target = \"probe\"\nkeys = [[0.0, 0.0, nan, 0.0]]",
                "three finite numbers",
            ),
            (
                "target = \"\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]",
                "whose transform moves",
            ),
            (
                "target = \"vector\"\nkeys = [[0.0, 0.0, 0.0, 0.0]]",
                "cannot move itself",
            ),
            (
                "target = \"probe\"\nstate = \"  \"\nkeys = [[0.0, 0.0, 0.0, 0.0]]",
                "a state has a name",
            ),
            ("keys = [[0.0, 0.0, 0.0, 0.0]]", "missing field `target`"),
            (
                "target = \"probe\"\nweight = -1.0\nkeys = [[0.0, 0.0, 0.0, 0.0]]",
                "a weight is zero or more",
            ),
        ] {
            let parsed = scene(&format!(
                concat!(
                    "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
                    "[[nodes]]\nid = \"vector\"\nkind = \"anim.vector\"\n[nodes.config]\n{}\n",
                ),
                config
            ));
            let (_, mount) = mounted(&parsed);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{config}: {message}");
        }
    }
    /// sin(45) = cos(45) = FRAC_1_SQRT_2, which is what a quarter turn writes.
    fn bao_half() -> f32 {
        std::f64::consts::FRAC_1_SQRT_2 as f32
    }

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
    fn a_document_spells_a_rotation_track_and_it_mounts_normalised() {
        // A document may write an unnormalised rotation; mounting normalises it
        // once so slerp's thresholds see unit quaternions.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 2.0], [2.0, 0.0, 1.0, 0.0, 0.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<RotationTrack>(mount.nodes["turn"]).unwrap();
        assert_eq!(track.target, "probe");
        assert_eq!(track.keys.len(), 2);
        assert_quat(
            quaternion_of(&track.keys[0]),
            [0.0, 0.0, 0.0, 1.0],
            0.0,
            "normalised first key",
        );
        assert_quat(
            quaternion_of(&track.keys[1]),
            [0.0, 1.0, 0.0, 0.0],
            2.0,
            "normalised second key",
        );
    }

    #[test]
    fn a_rotation_document_with_too_many_keys_is_refused() {
        // The memory guard on this kind: the scalar and vector kinds have the
        // same test, and this one was missing from the parameterised table.
        let mut config = String::from("target = \"probe\"\nkeys = [");
        for index in 0..4_097 {
            if index > 0 {
                config.push_str(", ");
            }
            config.push_str(&format!("[{index}.0, 0.0, 0.0, 0.0, 1.0]"));
        }
        config.push(']');
        let parsed = scene(&format!(
            concat!(
                "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
                "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n{}\n",
            ),
            config
        ));
        let (_, mount) = mounted(&parsed);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(message.contains("at most 4096"), "{message}");
    }

    #[test]
    fn a_morph_node_is_not_a_transform_target_for_another_track() {
        // `NotATrackNode` excludes every track kind. The rotation kind got its
        // victim test when A3 landed; the morph kind is the newest member and
        // the alias was not extended with it — a `anim.track` could name an
        // `anim.morph` node as its target and quietly move its Transform, the
        // exact bug the alias exists to prevent (a scene that does it passes
        // `validate`).
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let victim = app
            .world_mut()
            .spawn((
                Transform::from_xyz(7.0, 7.0, 7.0),
                SceneNodeRef {
                    id: "growing".into(),
                    kind: "anim.morph".into(),
                    plugin: "midori-anim".into(),
                },
                MorphTrack {
                    target: "probe".into(),
                    target_name: Some("tall".into()),
                    index: None,
                    clock: TrackClock::Scene,
                    interpolation: Interpolation::Linear,
                    keys: vec![[0.0, 0.0], [1.0, 1.0]],
                    mode: Mode::Once,
                    weight: 1.0,
                    state: None,
                },
            ))
            .id();
        app.world_mut().spawn(Track {
            target: "growing".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [1.0, 100.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let transform = app.world().get::<Transform>(victim).unwrap();
        assert_eq!(
            transform.translation.x, 7.0,
            "a morph track entity has to keep the transform the dispatcher set"
        );
    }
    #[test]
    fn a_rotation_node_is_not_a_transform_target_for_another_track() {
        // `NotATrackNode` excludes all three kinds, but the only victim the
        // existing test builds is a vector track entity — a rotation track
        // entity is what this kind adds to the exclusion and it was untested.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let victim = app
            .world_mut()
            .spawn((
                Transform::from_xyz(7.0, 7.0, 7.0),
                SceneNodeRef {
                    id: "turning".into(),
                    kind: "anim.rotation".into(),
                    plugin: "midori-anim".into(),
                },
                rotation_track(Interpolation::Linear, Mode::Once),
            ))
            .id();
        app.world_mut().spawn(Track {
            target: "turning".into(),
            property: Property::Position,
            clock: TrackClock::Scene,
            axis: Axis::X,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [1.0, 100.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        });
        app.update();
        let transform = app.world().get::<Transform>(victim).unwrap();
        assert_eq!(
            transform.translation.x, 7.0,
            "a rotation track entity has to keep the transform the dispatcher set"
        );
    }
    #[test]
    fn the_rotation_tick_reads_clock_state_and_weight_from_the_track() {
        // The mount tests pin that the component carries the document's values;
        // these pin that the TICK uses them. The mutation lane put the defaults
        // back into the tick and every assertion stayed green.
        let spawn = |clock: f64, frame: f64, track: RotationTrack| {
            let mut app = bevy::app::App::new();
            app.insert_resource(SceneClock::at(clock))
                .insert_resource(SceneFrame::at(frame))
                .add_systems(bevy::app::Update, move_along_the_clock);
            let cube = app
                .world_mut()
                .spawn((
                    Transform::default(),
                    SceneNodeRef {
                        id: "probe".into(),
                        kind: "block.thing".into(),
                        plugin: "blocks".into(),
                    },
                ))
                .id();
            app.world_mut().spawn(track);
            app.update();
            app.world().get::<Transform>(cube).unwrap().rotation
        };

        // clock: a frame-clock track reads the frame counter, not the seconds.
        let mut by_frame = rotation_track(Interpolation::Linear, Mode::Once);
        by_frame.clock = TrackClock::Frame;
        let rotation = spawn(0.5, 1.0, by_frame);
        let want = bevy::math::Quat::from_xyzw(0.0, bao_half(), 0.0, bao_half());
        assert!(
            (rotation.y - want.y).abs() < 1e-5,
            "a frame-clock track at frame 1 sits at the second key: {rotation:?}"
        );

        // weight: half a weight beside a full one means the slerp lands a
        // quarter of the way, not half way.
        let mut lighter = rotation_track(Interpolation::Linear, Mode::Once);
        lighter.weight = 1.0;
        lighter.keys = vec![
            [
                0.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            [
                1.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
        ];
        let mut heavier = rotation_track(Interpolation::Linear, Mode::Once);
        heavier.weight = 3.0;
        heavier.keys = vec![[0.0, 0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 0.0, 1.0]];
        let mut both = bevy::app::App::new();
        both.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let mixed = both
            .world_mut()
            .spawn((
                Transform::default(),
                SceneNodeRef {
                    id: "probe".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        both.world_mut().spawn(lighter);
        both.world_mut().spawn(heavier);
        both.update();
        let rotation = both.world().get::<Transform>(mixed).unwrap().rotation;
        // three.js: 1 against 3 slerps a quarter of the way from the first to
        // the second; the identity is the heavy one, so the answer is the
        // quarter turn (0, 0.1950903, 0, 0.9807853) — weights matter.
        assert!(
            (rotation.y - 0.195_090_3).abs() < 1e-4,
            "a 1:3 mix is a quarter turn, not a half: {rotation:?}"
        );

        // state: a track naming a state plays only while that state is playing.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.0))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let cube = app
            .world_mut()
            .spawn((
                Transform::default(),
                SceneNodeRef {
                    id: "probe".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        app.world_mut().spawn(Machine {
            keys: vec![("walk".into(), 0.0), ("run".into(), 2.0)],
            fade: 1.0,
        });
        let mut walking = rotation_track(Interpolation::Linear, Mode::Once);
        walking.keys = vec![
            [
                0.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
            [
                1.0,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
                0.0,
                std::f64::consts::FRAC_1_SQRT_2,
            ],
        ];
        walking.state = Some("run".into());
        app.world_mut().spawn(walking);
        app.update();
        // The scene is in `walk` at t = 0 and this track only plays in `run`:
        // the node keeps its identity.
        let rotation = app.world().get::<Transform>(cube).unwrap().rotation;
        assert!(
            rotation.y.abs() < 1e-5,
            "a track held in another state must not turn the node: {rotation:?}"
        );
    }
    #[test]
    fn a_rotation_track_writes_the_tick_its_slerped_orientation() {
        // End to end: the tick system turns the node to the slerped pose, and
        // two tracks on one node are slerped together.
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let cube = app
            .world_mut()
            .spawn((
                Transform::default(),
                SceneNodeRef {
                    id: "probe".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        app.world_mut()
            .spawn(rotation_track(Interpolation::Linear, Mode::Once));
        app.update();
        let rotation = app.world().get::<Transform>(cube).unwrap().rotation;
        let want = bevy::math::Quat::from_xyzw(0.0, 0.382_683_4, 0.0, 0.923_879_5);
        assert!(
            (rotation.y - want.y).abs() < 1e-5 && (rotation.w - want.w).abs() < 1e-5,
            "the tick wrote {rotation:?}, three.js says {want:?}"
        );
    }

    #[test]
    fn the_rotation_wires_are_read_from_the_document_not_from_the_defaults() {
        // `clock`, `interpolation`, `mode`, `weight` and `state` all fall back to
        // their defaults in serde, so a mount that stopped forwarding one would
        // still compile and still mount — the lane measured exactly that on the
        // scalar and vector kinds, and this kind has the same shape.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nclock = \"frame\"\ninterpolation = \"discrete\"\n",
            "mode = \"ping-pong\"\nweight = 0.25\nstate = \"walk\"\n",
            "keys = [[0.0, 0.0, 0.0, 0.0, 1.0], [2.0, 0.0, 1.0, 0.0, 0.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<RotationTrack>(mount.nodes["turn"]).unwrap();
        assert_eq!(track.clock, TrackClock::Frame);
        assert_eq!(track.interpolation, Interpolation::Discrete);
        assert_eq!(
            track.mode,
            Mode::PingPong,
            "mode is the document's, not the default"
        );
        assert_eq!(track.weight, 0.25, "weight is the document's, not 1.0");
        assert_eq!(track.state.as_deref(), Some("walk"));
    }

    #[test]
    fn a_rotation_track_written_above_its_target_is_refused_like_the_other_kinds() {
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("write the track after the node it moves"),
            "{message}"
        );
    }
    #[test]
    fn what_a_rotation_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            ("target = \"probe\"\nkeys = []", "at least one keyframe"),
            (
                "target = \"probe\"\nkeys = [[1.0, 0.0, 0.0, 0.0, 1.0], [0.0, 0.0, 0.0, 0.0, 1.0]]",
                "out of order",
            ),
            (
                "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, nan]]",
                "four finite numbers",
            ),
            (
                "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 0.0]]",
                "a zero quaternion has no orientation",
            ),
            (
                "target = \"\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "whose orientation turns",
            ),
            (
                "target = \"turn\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "cannot turn itself",
            ),
            (
                "target = \"probe\"\nweight = -1.0\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "a weight is zero or more",
            ),
            (
                "target = \"probe\"\nstate = \"  \"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "a state has a name",
            ),
            (
                "target = \"probe\"\ninterpolation = \"smooth\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "cannot be `smooth`",
            ),
            (
                "keys = [[0.0, 0.0, 0.0, 0.0, 1.0]]",
                "missing field `target`",
            ),
        ] {
            let parsed = scene(&format!(
                concat!(
                    "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
                    "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n{}\n",
                ),
                config
            ));
            let (_, mount) = mounted(&parsed);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{config}: {message}");
        }
    }

    #[test]
    fn a_rotation_track_and_an_euler_track_on_one_node_are_refused_both_ways() {
        // A quaternion track owns the whole orientation, so a scalar track on
        // `rotation` and it cannot both be the answer — in either order.
        let scalar_first = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"euler\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"rotation\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n",
        ));
        let (_, mount) = mounted(&scalar_first);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("anim.track") && !message.contains("anim.vector"),
            "a rotation track refuses the scalar that is actually there: {message}"
        );
        let quaternion_first = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"euler\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"rotation\"\naxis = \"y\"\nkeys = [[0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&quaternion_first);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        // The message has to name the kind that is actually there: a scalar
        // refused by a rotation track that said `anim.vector` sent the reader
        // looking for a node that is not in the scene (measured on the real
        // binary before this was fixed).
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("anim.rotation") && !message.contains("anim.vector"),
            "a rotation conflict names `anim.rotation`: {message}"
        );
        // A scalar track on ANOTHER property of the same node is fine.
        let other_property = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"turn\"\nkind = \"anim.rotation\"\n[nodes.config]\n",
            "target = \"probe\"\nkeys = [[0.0, 0.0, 0.0, 0.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"move\"\nkind = \"anim.track\"\n[nodes.config]\n",
            "target = \"probe\"\nproperty = \"position\"\naxis = \"x\"\nkeys = [[0.0, 0.0]]\n",
        ));
        let (_, mount) = mounted(&other_property);
        assert!(mount.is_clean(), "{:?}", mount.issues);
    }
    #[test]
    fn two_tracks_on_two_axes_of_one_node_both_apply() {
        let text = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"cube\"\nkind = \"block.thing\"\n[nodes.transform]\nx = 0.0\n\n[[nodes]]\nid = \"along-x\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"x\"\nkeys = [[0.0, 0.0], [1.0, 10.0]]\n\n[[nodes]]\nid = \"along-y\"\nkind = \"anim.track\"\n[nodes.config]\ntarget = \"cube\"\naxis = \"y\"\nkeys = [[0.0, 0.0], [1.0, 20.0]]\n",
        );
        let (_, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        // The axes are gathered before they are written, so neither track's
        // write depends on the order the query visited them in.
        let wanted = wanted_at(
            &[
                (
                    "cube".to_owned(),
                    Axis::X,
                    vec![[0.0, 0.0], [1.0, 10.0]],
                    Mode::Once,
                ),
                (
                    "cube".to_owned(),
                    Axis::Y,
                    vec![[0.0, 0.0], [1.0, 20.0]],
                    Mode::Once,
                ),
            ],
            0.5,
        );
        assert_eq!(wanted["cube:X"], 5.0);
        assert_eq!(wanted["cube:Y"], 10.0);
    }

    /// A material track writes a `MaterialWish` on its target, not a transform:
    /// `property = "tint"` fills the colour from the three axes, `property =
    /// "opacity"` fills the alpha, and two such tracks on one node fold into
    /// ONE wish. Round 231: three.js's `.material.color` / `.material.opacity`
    /// tracks had no midori counterpart until this.
    #[test]
    fn a_material_track_wishes_the_material_and_leaves_the_transform_alone()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .add_systems(bevy::app::Update, move_along_the_clock);
        let before = Transform::from_xyz(3.0, 0.0, 0.0);
        let cube = app
            .world_mut()
            .spawn((
                before,
                SceneNodeRef {
                    id: "cube".into(),
                    kind: "block.thing".into(),
                    plugin: "blocks".into(),
                },
            ))
            .id();
        for (property, axis, keys) in [
            (Property::Tint, Axis::X, vec![[0.0, 1.0], [1.0, 0.0]]),
            (Property::Tint, Axis::Y, vec![[0.0, 0.0], [1.0, 1.0]]),
            (Property::Tint, Axis::Z, vec![[0.0, 0.0], [1.0, 0.0]]),
            (Property::Opacity, Axis::X, vec![[0.0, 1.0], [1.0, 0.0]]),
        ] {
            app.world_mut().spawn(Track {
                target: "cube".into(),
                property,
                clock: TrackClock::Scene,
                axis,
                interpolation: Interpolation::Linear,
                keys,
                mode: Mode::Once,
                weight: 1.0,
                state: None,
            });
        }
        app.update();
        let world = app.world();
        let wish = world
            .get::<MaterialWish>(cube)
            .ok_or("no MaterialWish on the target")?;
        let color = wish.color.ok_or("no colour in the wish")?;
        assert!(
            (color.red - 0.5).abs() < 1e-6,
            "red half way: {}",
            color.red
        );
        assert!(
            (color.green - 0.5).abs() < 1e-6,
            "green half way: {}",
            color.green
        );
        assert!(color.blue.abs() < 1e-6, "blue stays 0: {}", color.blue);
        let opacity = wish.opacity.ok_or("no opacity in the wish")?;
        assert!((opacity - 0.5).abs() < 1e-6, "opacity half way: {opacity}");
        let after = world.get::<Transform>(cube).ok_or("no Transform")?;
        assert_eq!(*after, before, "a material track must not move the node");
        Ok(())
    }

    #[test]
    fn a_morph_document_mounts_and_its_wires_are_read_from_the_document() {
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"shape\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"gait\"\nkind = \"anim.fsm\"\n[nodes.config]\n",
            "keys = [[\"walk\", 0.0], [\"run\", 2.0]]\nfade = 1.0\n\n",
            "[[nodes]]\nid = \"grow\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"shape\"\ntarget_name = \"tall\"\nclock = \"frame\"\n",
            "interpolation = \"discrete\"\nmode = \"ping-pong\"\nweight = 0.25\n",
            "state = \"walk\"\nkeys = [[0.0, 0.0], [2.0, 1.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let track = world.get::<MorphTrack>(mount.nodes["grow"]).unwrap();
        assert_eq!(track.target, "shape");
        assert_eq!(track.target_name.as_deref(), Some("tall"));
        assert_eq!(track.clock, TrackClock::Frame);
        assert_eq!(track.interpolation, Interpolation::Discrete);
        assert_eq!(
            track.mode,
            Mode::PingPong,
            "mode is the document's, not the default"
        );
        assert_eq!(track.weight, 0.25, "weight is the document's, not 1.0");
        assert_eq!(track.state.as_deref(), Some("walk"));
    }

    #[test]
    fn what_a_morph_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            (
                "keys = []\ntarget = \"probe\"\ntarget_name = \"tall\"",
                "at least one keyframe",
            ),
            (
                "keys = [[1.0, 0.0], [0.0, 1.0]]\ntarget = \"probe\"\ntarget_name = \"tall\"",
                "out of order",
            ),
            (
                "keys = [[0.0, nan]]\ntarget = \"probe\"\ntarget_name = \"tall\"",
                "a finite weight",
            ),
            (
                "keys = [[0.0, 2.0]]\ntarget = \"probe\"\ntarget_name = \"tall\"",
                "a morph weight is from 0 to 1",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"\"\ntarget_name = \"tall\"",
                "whose morph targets move",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"grow\"\ntarget_name = \"tall\"",
                "cannot drive itself",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"probe\"",
                "has to say which target it drives",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"probe\"\ntarget_name = \"tall\"\nindex = 0",
                "or `index`, not both",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"probe\"\ntarget_name = \"  \"",
                "a name has letters",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"probe\"\ntarget_name = \"tall\"\nweight = -1.0",
                "a weight is zero or more",
            ),
            (
                "keys = [[0.0, 0.0]]\ntarget = \"probe\"\ntarget_name = \"tall\"\nstate = \"  \"",
                "a state has a name",
            ),
        ] {
            let parsed = scene(&format!(
                concat!(
                    "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
                    "[[nodes]]\nid = \"grow\"\nkind = \"anim.morph\"\n[nodes.config]\n{}\n",
                ),
                config
            ));
            let (_, mount) = mounted(&parsed);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{config}: {message}");
        }
    }

    #[test]
    fn a_morph_track_written_above_its_target_is_refused() {
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n",
            "[[nodes]]\nid = \"grow\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"probe\"\ntarget_name = \"tall\"\nkeys = [[0.0, 0.0]]\n\n",
            "[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n",
        ));
        let (_, mount) = mounted(&text);
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("write the track after the model it morphs"),
            "{message}"
        );
    }

    #[test]
    fn a_document_may_hold_two_morph_tracks_on_one_target() {
        // The mount used to refuse a second `anim.morph` on one target, which
        // made the track's `weight` a field nothing could observe. It is
        // allowed now — the tick blends the two — and the mutation lane
        // showed the document path had no test for it: putting the refusal
        // back left every test green. This is that test.
        let text = scene(concat!(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"probe\"\nkind = \"block.thing\"\n\n",
            "[[nodes]]\nid = \"light\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"probe\"\ntarget_name = \"tall\"\nweight = 1.0\n",
            "keys = [[0.0, 0.0], [1.0, 1.0]]\n\n",
            "[[nodes]]\nid = \"heavy\"\nkind = \"anim.morph\"\n[nodes.config]\n",
            "target = \"probe\"\ntarget_name = \"tall\"\nweight = 3.0\n",
            "keys = [[0.0, 0.0], [1.0, 0.0]]\n",
        ));
        let (world, mount) = mounted(&text);
        assert!(
            mount.is_clean(),
            "two morph tracks on one target mount together: {:?}",
            mount.issues
        );
        assert_eq!(
            world
                .get::<MorphTrack>(mount.nodes["light"])
                .unwrap()
                .weight,
            1.0
        );
        assert_eq!(
            world
                .get::<MorphTrack>(mount.nodes["heavy"])
                .unwrap()
                .weight,
            3.0
        );
    }
    #[test]
    fn a_name_and_an_index_addressing_the_same_target_still_blend() {
        // Two tracks on one target may spell the same slot two ways: one by
        // the glTF's name, one by `index`. The address is not the slot, so
        // they have to land in one bucket before blending — the seam lane
        // measured the two-bucket version: each blended alone and the last
        // write won, so the picture depended on document order.
        let mut app = morph_app();
        let mesh = spawn_morph_model(&mut app, "shape", &["tall"]);
        let mut by_name = morph_track_on("shape", Some("tall"), None);
        by_name.weight = 1.0;
        by_name.keys = vec![[0.0, 0.0], [1.0, 1.0]];
        let mut by_index = morph_track_on("shape", None, Some(0));
        by_index.weight = 3.0;
        by_index.keys = vec![[0.0, 0.0], [1.0, 0.0]];
        app.world_mut().spawn(by_name);
        app.world_mut().spawn(by_index);
        app.update();
        let weights = app
            .world()
            .get::<bevy::mesh::morph::MorphWeights>(mesh)
            .unwrap();
        // 0.5 at weight 1 beside 0.0 at weight 3: a quarter of the first.
        assert!(
            (weights.weights()[0] - 0.125).abs() < 1e-5,
            "the two spellings blend into one bucket, got {:?}",
            weights.weights()
        );
    }
    #[test]
    fn two_morph_tracks_on_one_target_blend_by_weight() {
        // Two morph tracks may drive the same target: they are mixed by
        // weight, as two scalar tracks on one axis are. (Refusing the second
        // one used to make `track.weight` a field nothing could observe: a
        // lone contributor's share normalises to the whole value, so no
        // combination of tracks and weights could tell 0.5 from 1.0.)
        let mut app = morph_app();
        let mesh = spawn_morph_model(&mut app, "shape", &["tall"]);
        let mut light = morph_track_on("shape", Some("tall"), None);
        light.weight = 1.0;
        light.keys = vec![[0.0, 0.0], [1.0, 1.0]];
        let mut heavy = morph_track_on("shape", Some("tall"), None);
        heavy.weight = 3.0;
        heavy.keys = vec![[0.0, 0.0], [1.0, 0.0]];
        app.world_mut().spawn(light);
        app.world_mut().spawn(heavy);
        app.update();
        let weights = app
            .world()
            .get::<bevy::mesh::morph::MorphWeights>(mesh)
            .unwrap();
        // The clip at 0.5 s reads 0.5; the other track reads 0.0; weights
        // 1 and 3 give a quarter of the first: (0.5*1 + 0*3)/4 = 0.125.
        assert!(
            (weights.weights()[0] - 0.125).abs() < 1e-5,
            "weighted mean of 0.5 and 0.0 at 1:3 is 0.125, got {:?}",
            weights.weights()
        );
    }
    /// A morph track with everything the tests below vary left at its default.
    fn morph_track_on(target: &str, name: Option<&str>, index: Option<usize>) -> MorphTrack {
        MorphTrack {
            target: target.into(),
            target_name: name.map(str::to_string),
            index,
            clock: TrackClock::Scene,
            interpolation: Interpolation::Linear,
            keys: vec![[0.0, 0.0], [1.0, 1.0]],
            mode: Mode::Once,
            weight: 1.0,
            state: None,
        }
    }

    /// A model the way the dispatcher mounts one: a node, a slot under it, and
    /// the mesh under the slot — with the `MorphWeights` on the mesh entity and
    /// a `Mesh` asset carrying the names, exactly where bevy_gltf puts them.
    fn spawn_morph_model(app: &mut bevy::app::App, id: &str, names: &[&str]) -> Entity {
        use bevy::mesh::PrimitiveTopology;
        let mut mesh = bevy::mesh::Mesh::new(
            PrimitiveTopology::TriangleList,
            bevy::asset::RenderAssetUsages::default(),
        );
        mesh.set_morph_target_names(names.iter().map(|name| (*name).to_string()).collect());
        let handle = app
            .world_mut()
            .resource_mut::<bevy::asset::Assets<bevy::mesh::Mesh>>()
            .add(mesh);
        let weights =
            bevy::mesh::morph::MorphWeights::new(vec![0.0f32; names.len()], Some(handle)).unwrap();
        let mut mesh_entity = Entity::PLACEHOLDER;
        app.world_mut()
            .spawn((
                SceneNodeRef {
                    id: id.into(),
                    kind: "model.gltf".into(),
                    plugin: "midori-model".into(),
                },
                Transform::default(),
            ))
            .with_children(|node| {
                node.spawn(Transform::default()).with_children(|slot| {
                    mesh_entity = slot.spawn((weights, Transform::default())).id();
                });
            });
        mesh_entity
    }

    fn morph_app() -> bevy::app::App {
        let mut app = bevy::app::App::new();
        app.insert_resource(SceneClock::at(0.5))
            .insert_resource(SceneFrame::at(0.0))
            .insert_resource(bevy::asset::Assets::<bevy::mesh::Mesh>::default())
            .add_systems(bevy::app::Update, move_along_the_clock);
        app
    }

    #[test]
    fn the_morph_tick_writes_the_weight_the_curve_reads() {
        // The integration path the mutation lane found unguarded: the curve is
        // read, the weight goes into `MorphWeights`, and the slot is the one
        // the name points at. Deleting the write, or writing slot 0 for every
        // name, left every assertion green before this test.
        let mut app = morph_app();
        let mesh = spawn_morph_model(&mut app, "shape", &["tall", "wide"]);
        app.world_mut()
            .spawn(morph_track_on("shape", Some("wide"), None));
        app.update();
        let weights = app
            .world()
            .get::<bevy::mesh::morph::MorphWeights>(mesh)
            .unwrap();
        // The clip at 0.5 s reads 0.5; `wide` is slot 1, so the FIRST slot has
        // to stay zero — that is what tells a lookup from a `get_mut(0)`.
        assert!(
            (weights.weights()[1] - 0.5).abs() < 1e-5,
            "the named target got the weight: {:?}",
            weights.weights()
        );
        assert_eq!(
            weights.weights()[0],
            0.0,
            "and the other slot was left alone: {:?}",
            weights.weights()
        );
    }

    #[test]
    fn the_morph_tick_weighs_its_track_and_holds_it_in_its_state() {
        // Both wires the mutation lane put the defaults back into: the track's
        // own `weight` (multiplied by the state's) and the state gate.
        let mut app = morph_app();
        let mesh = spawn_morph_model(&mut app, "shape", &["tall"]);
        let mut track = morph_track_on("shape", Some("tall"), None);
        track.weight = 0.5;
        app.world_mut().spawn(track);
        app.update();
        let weights = app
            .world()
            .get::<bevy::mesh::morph::MorphWeights>(mesh)
            .unwrap();
        // Half a weight on a lone track normalises to the whole clip, as the
        // scalar kind does — the share is of the mix, not of the pose.
        assert!(
            (weights.weights()[0] - 0.5).abs() < 1e-5,
            "the curve's reading reached the target: {:?}",
            weights.weights()
        );

        // A track naming a state the scene is not in must not write at all.
        let mut app = morph_app();
        let mesh = spawn_morph_model(&mut app, "shape", &["tall"]);
        app.world_mut().spawn(Machine {
            keys: vec![("walk".into(), 0.0), ("run".into(), 2.0)],
            fade: 1.0,
        });
        let mut track = morph_track_on("shape", Some("tall"), None);
        track.state = Some("run".into());
        app.world_mut().spawn(track);
        app.update();
        let weights = app
            .world()
            .get::<bevy::mesh::morph::MorphWeights>(mesh)
            .unwrap();
        assert_eq!(
            weights.weights()[0],
            0.0,
            "a track held in another state must not move the target: {:?}",
            weights.weights()
        );
    }

    #[test]
    fn a_morph_entity_is_found_in_the_models_own_subtree_and_nowhere_else() {
        // `morph_in_subtree` is what tells one model's mesh from another's —
        // and from a model nested inside this one (the second asset root).
        // The mutation lane found it with only the render still behind it.
        let mut world = bevy::ecs::world::World::new();
        let make_model = |world: &mut bevy::ecs::world::World, nested: bool| {
            let mut mesh = Entity::PLACEHOLDER;
            let model = world
                .spawn_empty()
                .with_children(|node| {
                    node.spawn(WorldAssetRoot::default()).with_children(|slot| {
                        mesh = slot
                            .spawn(bevy::mesh::morph::MorphWeights::new(vec![0.0], None).unwrap())
                            .id();
                        if nested {
                            slot.spawn(WorldAssetRoot::default())
                                .with_children(|inner| {
                                    inner.spawn(
                                        bevy::mesh::morph::MorphWeights::new(vec![0.0], None)
                                            .unwrap(),
                                    );
                                });
                        }
                    });
                })
                .id();
            (model, mesh)
        };
        let (plain, plain_mesh) = make_model(&mut world, false);
        let (with_nested, own_mesh) = make_model(&mut world, true);
        let mut children_state = bevy::ecs::system::SystemState::<
            Query<&bevy::ecs::hierarchy::Children>,
        >::new(&mut world);
        let mut morphs_state = bevy::ecs::system::SystemState::<
            Query<&bevy::mesh::morph::MorphWeights>,
        >::new(&mut world);
        let mut roots_state =
            bevy::ecs::system::SystemState::<Query<(), With<WorldAssetRoot>>>::new(&mut world);
        let children = children_state.get(&world).unwrap();
        let morphs = morphs_state.get(&world).unwrap();
        let roots = roots_state.get(&world).unwrap();
        assert_eq!(
            morph_in_subtree(&plain, &children, &morphs, &roots),
            Some(plain_mesh),
            "a model finds the morph entity in its own asset"
        );
        assert_eq!(
            morph_in_subtree(&with_nested, &children, &morphs, &roots),
            Some(own_mesh),
            "and stops at the nested model's root"
        );
    }

    #[test]
    fn the_manifest_is_valid_and_the_code_implements_what_it_declares() {
        let plugin = AnimPlugin::new();
        plugin.manifest().validate().unwrap();
        assert_eq!(plugin.manifest().id, "midori-anim");
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(
            kinds,
            [
                "anim.track",
                "anim.vector",
                "anim.rotation",
                "anim.morph",
                "anim.fsm"
            ]
        );
        assert!(plugin.owns("anim.track"));
        assert!(plugin.owns("anim.vector"));
        assert!(plugin.owns("anim.rotation"));
        assert!(plugin.owns("anim.morph"));
        assert!(plugin.owns("anim.fsm"));
    }
}
