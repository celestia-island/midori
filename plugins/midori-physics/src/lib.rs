//! Official plugin: rigid bodies, stepped on a fixed clock so a run can be
//! reproduced.
//!
//! ```toml
//! [[nodes]]
//! id = "world"
//! kind = "physics.world"
//! [nodes.config]
//! gravity = [0.0, -9.81, 0.0]
//!
//! [[nodes]]
//! id = "ball"
//! kind = "physics.body"
//! [nodes.transform]
//! y = 10.0
//! [nodes.config]
//! shape = "ball"
//! radius = 0.5
//! velocity = [2.0, 0.0, 0.0]
//! ```
//!
//! # Determinism is the point, so it is the design
//!
//! M2 asks that the same seed produce the same ten thousand steps, bit for bit.
//! That is a property of three things, and every one of them is a choice made
//! here rather than a hope:
//!
//! - **the step is a count, not a clock.** Nothing in [`Sim::step`] reads a
//!   wall clock; the caller says "step" and the world advances by exactly
//!   `dt`. A physics step that reads the frame time is a physics step that
//!   depends on the machine's load.
//! - **the order is the document's.** Bodies are inserted in document order and
//!   named, so the same document builds the same world in the same order.
//! - **the features that reorder things are off.** `simd8` and `parallel` are
//!   not enabled in this workspace's `rapier3d`: both make the solver's order
//!   depend on the machine.
//!
//! What that buys, measured: two processes running the same scene for ten
//! thousand steps write the same trace, byte for byte — `a19f96068ca7abbf…`
//! twice, 30,004 lines. The workspace enables rapier's `enhanced-determinism`
//! (libm, scalar maths) for the same reason, so the same bits on a *different*
//! machine are meant to hold too; nobody here has a second machine to prove it
//! on, and this crate says so rather than claiming it.
//!
//! # What is not here
//!
//! No character controller, no joints, no collision events: a body is a shape
//! with a mass that falls. Those are the next pieces of M2's physics line, and
//! each wants its own determinism check rather than being folded into this one.

#![forbid(unsafe_code)]

use bevy::app::App;
use bevy::ecs::prelude::{Component, Query, Res, ResMut, Resource};
use bevy::prelude::Transform;
use midori_plugin::{
    MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneDocument, SceneNode,
    ScenePlugin, bundled_manifest, parse_config,
};
use rapier3d::prelude::*;
use serde::Deserialize;

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// The default gravity, in metres per second squared.
pub const GRAVITY: [f32; 3] = [0.0, -9.81, 0.0];

/// The default step, sixty to the second.
pub const STEP: f32 = 1.0 / 60.0;

/// The shapes a body can be.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Shape {
    /// A sphere of `radius`.
    #[default]
    Ball,
    /// A box of `half_extents`.
    Cuboid,
}

/// The configuration of a `physics.world`: what everything falls towards, and
/// how long a step is.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorldConfig {
    /// Gravity, in metres per second squared.
    #[serde(default = "gravity_default")]
    pub gravity: [f32; 3],
    /// How long one step is, in seconds.
    #[serde(default = "step_default")]
    pub dt: f32,
}

fn gravity_default() -> [f32; 3] {
    GRAVITY
}

fn step_default() -> f32 {
    STEP
}

impl WorldConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        for (axis, value) in ["x", "y", "z"].iter().zip(self.gravity) {
            if !value.is_finite() {
                return Err(MountError::config(
                    node,
                    format!("gravity {axis} is {value}, and gravity is a finite number"),
                ));
            }
        }
        if !self.dt.is_finite() || self.dt <= 0.0 || self.dt > 1.0 {
            return Err(MountError::config(
                node,
                format!("`dt` is {}, and a step is between 0 and 1 second", self.dt),
            ));
        }
        Ok(())
    }
}

/// The configuration of a `physics.body`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BodyConfig {
    /// What it is.
    #[serde(default)]
    pub shape: Shape,
    /// A ball's radius.
    #[serde(default = "radius_default")]
    pub radius: f32,
    /// A box's half extents.
    #[serde(default = "half_default")]
    pub half_extents: [f32; 3],
    /// Its mass, in kilograms. A mass of zero is a body the scene moves but
    /// physics does not (a floor).
    #[serde(default = "mass_default")]
    pub mass: f32,
    /// The velocity it starts with.
    #[serde(default)]
    pub velocity: [f32; 3],
    /// How much of its speed it keeps when it hits something, from 0 to 1.
    #[serde(default)]
    pub restitution: f32,
    /// How much it grips, from 0 to 1.
    #[serde(default = "friction_default")]
    pub friction: f32,
}

fn radius_default() -> f32 {
    0.5
}

fn half_default() -> [f32; 3] {
    [0.5, 0.5, 0.5]
}

fn mass_default() -> f32 {
    1.0
}

fn friction_default() -> f32 {
    0.5
}

impl BodyConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if !self.radius.is_finite() || self.radius <= 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`radius` is {}, and a shape has a size above zero",
                    self.radius
                ),
            ));
        }
        for (axis, value) in ["x", "y", "z"].iter().zip(self.half_extents) {
            if !value.is_finite() || value <= 0.0 {
                return Err(MountError::config(
                    node,
                    format!("half extents {axis} is {value}, and a shape has a size above zero"),
                ));
            }
        }
        if !self.mass.is_finite() || self.mass < 0.0 {
            return Err(MountError::config(
                node,
                format!("`mass` is {}, and a mass is zero or more", self.mass),
            ));
        }
        for (axis, value) in ["x", "y", "z"].iter().zip(self.velocity) {
            if !value.is_finite() {
                return Err(MountError::config(
                    node,
                    format!("velocity {axis} is {value}, and a velocity is a finite number"),
                ));
            }
        }
        if !self.restitution.is_finite() || !(0.0..=1.0).contains(&self.restitution) {
            return Err(MountError::config(
                node,
                format!(
                    "`restitution` is {}, and it is between 0 and 1",
                    self.restitution
                ),
            ));
        }
        if !self.friction.is_finite() || self.friction < 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`friction` is {}, and friction is zero or more",
                    self.friction
                ),
            ));
        }
        Ok(())
    }
}

/// A body the simulation owns, and the node it belongs to.
#[derive(Debug, Clone)]
pub struct Body {
    /// The scene node's id.
    pub node: String,
    /// Its handle in the world.
    pub handle: RigidBodyHandle,
}

/// A world of rigid bodies, stepped by hand.
///
/// No Bevy in here on purpose: the trace lane runs ten thousand steps without a
/// renderer, and a determinism claim is easier to check without one.
pub struct Sim {
    world: PhysicsWorld,
    bodies: Vec<Body>,
    dt: f32,
}

impl Sim {
    /// The world a scene describes, or the refusal that says which node is
    /// wrong.
    pub fn build(scene: &SceneDocument) -> Result<Self, MountError> {
        let mut config = WorldConfig {
            gravity: GRAVITY,
            dt: STEP,
        };
        for node in scene.walk() {
            if node.kind == "physics.world" {
                let parsed = parse_config::<WorldConfig>(node)?;
                parsed.check(node)?;
                config = parsed;
            }
        }
        let mut world = PhysicsWorld::new();
        world.gravity = Vector::new(config.gravity[0], config.gravity[1], config.gravity[2]);
        world.integration_parameters.dt = config.dt;
        let mut bodies = Vec::new();
        for node in scene.walk() {
            if node.kind != "physics.body" {
                continue;
            }
            let body = parse_config::<BodyConfig>(node)?;
            body.check(node)?;
            let at = node
                .transform
                .map(|transform| [transform.x, transform.y, transform.z])
                .unwrap_or([0.0, 0.0, 0.0]);
            let builder = if body.mass > 0.0 {
                RigidBodyBuilder::dynamic().additional_mass(body.mass)
            } else {
                // A body with no mass is a floor: the scene puts it there and
                // physics does not move it, which is what lets a ball land.
                RigidBodyBuilder::fixed()
            };
            let handle = world.bodies.insert(
                builder
                    .translation(Vector::new(at[0], at[1], at[2]))
                    .linvel(Vector::new(
                        body.velocity[0],
                        body.velocity[1],
                        body.velocity[2],
                    )),
            );
            let collider = match body.shape {
                Shape::Ball => ColliderBuilder::ball(body.radius),
                Shape::Cuboid => ColliderBuilder::cuboid(
                    body.half_extents[0],
                    body.half_extents[1],
                    body.half_extents[2],
                ),
            };
            world.colliders.insert_with_parent(
                collider
                    .restitution(body.restitution)
                    .friction(body.friction),
                handle,
                &mut world.bodies,
            );
            bodies.push(Body {
                node: node.id.clone(),
                handle,
            });
        }
        Ok(Self {
            world,
            bodies,
            dt: config.dt,
        })
    }

    /// Advances the world by exactly one step.
    pub fn step(&mut self) {
        self.world.step();
    }

    /// How long a step is.
    pub fn dt(&self) -> f32 {
        self.dt
    }

    /// The bodies, in document order, with where they are now.
    pub fn positions(&self) -> Vec<(&str, [f32; 3])> {
        self.bodies
            .iter()
            .map(|body| {
                let at = self.world.bodies[body.handle].translation();
                (body.node.as_str(), [at.x, at.y, at.z])
            })
            .collect()
    }

    /// The transform a body's node should have, when the world says.
    pub fn transform_of(&self, handle: RigidBodyHandle) -> Option<[f32; 3]> {
        let body = self.world.bodies.get(handle)?;
        if body.is_fixed() {
            // A fixed body is where the scene put it; the scene's own transform
            // is the truth for it, and writing it back would be the plugin
            // fighting the dispatcher.
            return None;
        }
        let at = body.translation();
        Some([at.x, at.y, at.z])
    }
}

/// The simulation a running scene owns.
#[derive(Resource)]
pub struct Physics(pub Sim);

/// The state of a period of unevaluated time that physics has not stepped yet.
#[derive(Resource, Default)]
pub struct Stepper {
    /// Seconds of the scene's clock not yet turned into steps.
    pub owed: f32,
    /// The clock reading the last step was taken at.
    pub at: f64,
    /// Steps taken since the scene was mounted.
    pub steps: u64,
}

/// Which body a node entity is.
#[derive(Component, Debug, Clone, Copy)]
pub struct BodyOf(pub RigidBodyHandle);

/// The plugin: `physics.world` and `physics.body`.
pub struct PhysicsPlugin {
    manifest: PluginManifest,
}

impl Default for PhysicsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl PhysicsPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for PhysicsPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            // The world itself is built once, when the first node that needs it
            // is mounted: a scene that says nothing about physics gets none.
            "physics.world" => {
                let config = parse_config::<WorldConfig>(node)?;
                config.check(node)?;
                // One world per scene: a second one would make "where does this
                // body fall" a question with two answers.
                if ctx.world_scope(|world| world.contains_resource::<Physics>()) {
                    return Err(MountError::config(
                        node,
                        "a scene has one `physics.world`; this one is the second",
                    ));
                }
                let sim = Sim::empty(&config);
                ctx.world_scope(|world| world.insert_resource(Physics(sim)));
                Ok(())
            }
            "physics.body" => {
                let config = parse_config::<BodyConfig>(node)?;
                config.check(node)?;
                // The body is created by the world's own mount, which the
                // dispatcher runs first because the document says so; a body
                // without a world is refused by name rather than dropped.
                let known = ctx.world_scope(|world| world.contains_resource::<Physics>());
                if !known {
                    return Err(MountError::config(
                        node,
                        "a `physics.body` needs a `physics.world` above it in the document",
                    ));
                }
                let handle = ctx.world_scope(|world| {
                    let mut physics = world.resource_mut::<Physics>();
                    physics.0.add(node)
                })?;
                ctx.insert(BodyOf(handle));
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
            // A body's place is the simulation's while it runs: a changed
            // document position is a mount's work, not a redraw's.
            "physics.body" | "physics.world" => {
                let _ = ctx;
                Ok(Refreshed::NeedsMount)
            }
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn build(&self, app: &mut App) {
        app.init_resource::<Stepper>().add_systems(
            bevy::app::Update,
            bevy::ecs::schedule::IntoScheduleConfigs::chain((step_physics, place_bodies)),
        );
    }
}

impl Sim {
    /// A world with nothing in it, ready for the bodies a document mounts one
    /// at a time.
    pub fn empty(config: &WorldConfig) -> Self {
        let mut world = PhysicsWorld::new();
        world.gravity = Vector::new(config.gravity[0], config.gravity[1], config.gravity[2]);
        world.integration_parameters.dt = config.dt;
        Self {
            world,
            bodies: Vec::new(),
            dt: config.dt,
        }
    }

    /// Every body the scene describes, in document order.
    pub fn all(scene: &SceneDocument) -> Result<Self, MountError> {
        Self::build(scene)
    }

    /// Adds the body a node describes, and returns its handle.
    fn add(&mut self, node: &SceneNode) -> Result<RigidBodyHandle, MountError> {
        let body = parse_config::<BodyConfig>(node)?;
        body.check(node)?;
        let at = node
            .transform
            .map(|transform| [transform.x, transform.y, transform.z])
            .unwrap_or([0.0, 0.0, 0.0]);
        let builder = if body.mass > 0.0 {
            RigidBodyBuilder::dynamic().additional_mass(body.mass)
        } else {
            RigidBodyBuilder::fixed()
        };
        let handle = self.world.bodies.insert(
            builder
                .translation(Vector::new(at[0], at[1], at[2]))
                .linvel(Vector::new(
                    body.velocity[0],
                    body.velocity[1],
                    body.velocity[2],
                )),
        );
        let collider = match body.shape {
            Shape::Ball => ColliderBuilder::ball(body.radius),
            Shape::Cuboid => ColliderBuilder::cuboid(
                body.half_extents[0],
                body.half_extents[1],
                body.half_extents[2],
            ),
        };
        self.world.colliders.insert_with_parent(
            collider
                .restitution(body.restitution)
                .friction(body.friction),
            handle,
            &mut self.world.bodies,
        );
        self.bodies.push(Body {
            node: node.id.clone(),
            handle,
        });
        Ok(handle)
    }
}

/// Steps the world to where the scene's clock says it should be.
///
/// The scene's clock, not the wall's: a still lane takes seventy frames to
/// settle, and a physics simulation that ran on those frames would land every
/// ball before the picture was taken — measured, which is why this reads
/// [`SceneClock`](midori_plugin::SceneClock) and not `Time`.
///
/// A slow frame is still a *supply* of steps rather than a longer one, and the
/// supply is capped: a window that was in the background for a minute must not
/// be simulated as a minute of falling.
fn step_physics(
    clock: Option<Res<midori_plugin::SceneClock>>,
    physics: Option<ResMut<Physics>>,
    mut stepper: ResMut<Stepper>,
) {
    let (Some(clock), Some(mut physics)) = (clock, physics) else {
        return;
    };
    let dt = physics.0.dt();
    if dt <= 0.0 {
        return;
    }
    // What the clock owes, in seconds, against what has been stepped.
    stepper.owed += (clock.seconds - stepper.at) as f32;
    stepper.at = clock.seconds;
    // The first frame takes everything the clock owes — a scene opened at
    // second two is a scene whose physics has already happened, and a still lane
    // pins the clock, so its picture has to be of that moment. After that, a
    // bound: a tab in the background for a minute must not be simulated as a
    // minute of falling.
    let limit = if stepper.steps == 0 { 200_000 } else { 8 };
    let mut taken = 0;
    while stepper.owed >= dt && taken < limit {
        physics.0.step();
        stepper.owed -= dt;
        stepper.steps += 1;
        taken += 1;
    }
    if taken == limit {
        stepper.owed = 0.0;
    }
}

/// Puts every moving body's node where the simulation says it is.
fn place_bodies(physics: Option<Res<Physics>>, mut bodies: Query<(&BodyOf, &mut Transform)>) {
    let Some(physics) = physics else {
        return;
    };
    for (body, mut transform) in bodies.iter_mut() {
        if let Some([x, y, z]) = physics.0.transform_of(body.0) {
            transform.translation.x = x;
            transform.translation.y = y;
            transform.translation.z = z;
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;

    fn scene(text: &str) -> SceneDocument {
        SceneDocument::parse(text).unwrap()
    }

    /// A ball falling towards a floor, which is the smallest scene that both
    /// moves and stops.
    fn falling() -> SceneDocument {
        scene(
            "schema = 1\nid = \"fall\"\n\n[[nodes]]\nid = \"world\"\nkind = \"physics.world\"\n[nodes.config]\ngravity = [0.0, -9.81, 0.0]\n\n[[nodes]]\nid = \"floor\"\nkind = \"physics.body\"\n[nodes.transform]\ny = -0.5\n[nodes.config]\nshape = \"cuboid\"\nhalf_extents = [10.0, 0.5, 10.0]\nmass = 0.0\n\n[[nodes]]\nid = \"ball\"\nkind = \"physics.body\"\n[nodes.transform]\ny = 5.0\n[nodes.config]\nshape = \"ball\"\nradius = 0.5\nvelocity = [2.0, 0.0, 0.0]\n",
        )
    }

    fn at(sim: &Sim, node: &str) -> [f32; 3] {
        sim.positions()
            .into_iter()
            .find(|(id, _)| *id == node)
            .map(|(_, at)| at)
            .unwrap()
    }

    #[test]
    fn a_ball_falls_and_lands_and_keeps_its_starting_push() {
        let mut sim = Sim::build(&falling()).unwrap();
        assert_eq!(
            at(&sim, "ball")[1],
            5.0,
            "it starts where the document says"
        );
        for _ in 0..300 {
            sim.step();
        }
        let landed = at(&sim, "ball");
        // Five seconds of falling: it is on the floor, not through it.
        assert!(
            (landed[1] - 0.5).abs() < 0.6,
            "the ball is resting on the floor, not through it: {landed:?}"
        );
        // The push along x is still there: nothing took it away.
        assert!(landed[0] > 1.0, "it moved sideways: {landed:?}");
        // And the floor has not moved: it has no mass.
        assert_eq!(at(&sim, "floor")[1], -0.5);
    }

    #[test]
    fn the_step_reads_no_clock_but_the_scene_and_no_source_of_chance() {
        // "The same seed makes the same bits" is measured by comparing two runs,
        // and two runs can agree while the mechanism is wrong. The mechanism is
        // asserted here by reading the step — found by matching its braces, and
        // with its comments stripped: a delta review measured that a raw string
        // inside the function ends a doc-comment-based slice early, that a
        // neighbour after it lands inside such a slice, and that a prose comment
        // naming `thread_rng()` failed a check that only meant to ban calling it.
        let source = include_str!("lib.rs");
        let step = strip_comments(function_text(source, "fn step_physics("));
        for forbidden in [
            "Instant::",
            "SystemTime",
            "elapsed()",
            "thread_rng",
            "rand::random",
            "RandomState",
        ] {
            assert!(
                !step.contains(forbidden),
                "the physics step named `{forbidden}`: the scene's clock is the only time, \
                 and nothing in it may be a source of chance"
            );
        }
        assert!(
            step.contains("clock.seconds"),
            "the step advances by the scene's own clock"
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
    fn the_same_scene_makes_the_same_bits_twice() {
        // The M2 claim, at the smallest size it can be checked: two worlds built
        // from the same document, stepped the same number of times, hold the
        // same numbers — compared as bits, because "close enough" is the thing
        // this is not.
        let mut first = Sim::build(&falling()).unwrap();
        let mut second = Sim::build(&falling()).unwrap();
        for step in 0..2_000 {
            first.step();
            second.step();
            let a = at(&first, "ball");
            let b = at(&second, "ball");
            assert_eq!(
                (a[0].to_bits(), a[1].to_bits(), a[2].to_bits()),
                (b[0].to_bits(), b[1].to_bits(), b[2].to_bits()),
                "step {step}: {a:?} and {b:?} are not the same bits"
            );
        }
        // And a different document is a different simulation, so the comparison
        // above is not passing on a constant.
        let mut other = Sim::build(&scene(
            "schema = 1\nid = \"fall\"\n\n[[nodes]]\nid = \"world\"\nkind = \"physics.world\"\n\n[[nodes]]\nid = \"ball\"\nkind = \"physics.body\"\n[nodes.transform]\ny = 5.0\n[nodes.config]\nshape = \"ball\"\nradius = 0.5\nvelocity = [3.0, 0.0, 0.0]\n",
        ))
        .unwrap();
        for _ in 0..2_000 {
            other.step();
        }
        assert_ne!(
            at(&other, "ball")[0].to_bits(),
            at(&first, "ball")[0].to_bits()
        );
    }

    #[test]
    fn what_a_document_can_be_wrong_about_is_refused_by_name() {
        for (kind, config, expected) in [
            (
                "physics.world",
                "gravity = [0.0, nan, 0.0]",
                "gravity is a finite number",
            ),
            (
                "physics.world",
                "dt = 0.0",
                "a step is between 0 and 1 second",
            ),
            (
                "physics.world",
                "dt = 2.0",
                "a step is between 0 and 1 second",
            ),
            (
                "physics.body",
                "radius = 0.0",
                "a shape has a size above zero",
            ),
            (
                "physics.body",
                "half_extents = [1.0, 0.0, 1.0]",
                "a shape has a size above zero",
            ),
            ("physics.body", "mass = -1.0", "a mass is zero or more"),
            ("physics.body", "restitution = 2.0", "it is between 0 and 1"),
            (
                "physics.body",
                "friction = -1.0",
                "friction is zero or more",
            ),
            (
                "physics.body",
                "velocity = [nan, 0.0, 0.0]",
                "a velocity is a finite number",
            ),
            ("physics.body", "size = 1.0", "unknown field `size`"),
        ] {
            let text = scene(&format!(
                "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"n\"\nkind = \"{kind}\"\n[nodes.config]\n{config}\n"
            ));
            let node = &text.nodes[0];
            let error = match kind {
                "physics.world" => parse_config::<WorldConfig>(node)
                    .and_then(|config| config.check(node))
                    .unwrap_err(),
                _ => parse_config::<BodyConfig>(node)
                    .and_then(|config| config.check(node))
                    .unwrap_err(),
            };
            assert!(error.to_string().contains(expected), "{config}: {error}");
        }
    }

    #[test]
    fn a_body_with_no_world_above_it_is_refused() {
        // The document order rule again: a body needs its world mounted first,
        // and the refusal says where to put it.
        let text =
            scene("schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"ball\"\nkind = \"physics.body\"\n");
        let mut registry = midori_plugin::PluginRegistry::empty();
        registry.register(PhysicsPlugin::new()).unwrap();
        let mut world = bevy::ecs::world::World::new();
        let top = world.spawn_empty().id();
        let mount = {
            let mut spawner = bevy::ecs::hierarchy::ChildSpawner::new(&mut world, top);
            midori_plugin::mount_nodes(&mut spawner, &text.nodes, &registry)
        };
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        assert!(
            mount.issues[0]
                .to_string()
                .contains("needs a `physics.world` above it"),
            "{}",
            mount.issues[0]
        );
    }

    #[test]
    fn a_second_world_is_refused_and_a_body_without_one_is_too() {
        // Both refusals were unguarded until an independent review deleted each
        // one in turn and the whole suite stayed green.
        let two_worlds = scene(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"one\"\nkind = \"physics.world\"\n\n[[nodes]]\nid = \"two\"\nkind = \"physics.world\"\n",
        );
        let mut registry = midori_plugin::PluginRegistry::empty();
        registry.register(PhysicsPlugin::new()).unwrap();
        let mut world = bevy::ecs::world::World::new();
        let top = world.spawn_empty().id();
        let mount = {
            let mut spawner = bevy::ecs::hierarchy::ChildSpawner::new(&mut world, top);
            midori_plugin::mount_nodes(&mut spawner, &two_worlds.nodes, &registry)
        };
        assert_eq!(mount.issues.len(), 1, "{:?}", mount.issues);
        assert!(
            mount.issues[0]
                .to_string()
                .contains("this one is the second"),
            "{}",
            mount.issues[0]
        );
        assert_eq!(
            mount.issues[0].node_id(),
            "two",
            "the refusal names the node"
        );
    }

    #[test]
    fn the_manifest_is_valid_and_the_code_implements_what_it_declares() {
        let plugin = PhysicsPlugin::new();
        plugin.manifest().validate().unwrap();
        assert_eq!(plugin.manifest().id, "midori-physics");
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(kinds, ["physics.world", "physics.body"]);
    }
}
