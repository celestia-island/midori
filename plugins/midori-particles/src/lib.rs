//! Official plugin: a field of particles that thins itself out when the frame
//! is late.
//!
//! ```toml
//! [[nodes]]
//! id = "swarm"
//! kind = "particles.field"
//! [nodes.config]
//! count = 100000        # what the document asks for
//! spread = [6.0, 3.0, 6.0]
//! size = 0.04
//! color = "#58a6ff"
//! speed = 0.6
//! seed = 7
//! budget_millis = 40.0  # what a frame may cost before the field thins
//! ```
//!
//! # What "automatic" means here, and what it does not
//!
//! The document names a **count it would like**; the machine decides how many it
//! can actually draw, from the frame time it is really getting. That is the M1
//! sentence ("a hundred thousand particles with automatic tiering, and no
//! crash") taken literally: a scene cannot know what GPU it will be shown on, so
//! the number of particles drawn is a **measurement**, not a constant, and the
//! document says what it would *like*.
//!
//! The rule is deliberately dull and deliberately hysteretic:
//!
//! - a frame over `budget_millis * 1.5` halves the population (to a floor of
//!   [`FLOOR`] — a field of four particles is not a field);
//! - a frame under `budget_millis * 0.6` grows it by half again, up to the count
//!   the document asked for;
//! - anything in between keeps it.
//!
//! The dead band is what stops it flapping between two populations for the whole
//! run: a rule without one oscillates, and an oscillating field is a field that
//! will be judged at the wrong number whenever it is measured.
//!
//! **Starting small and growing is deliberate.** A scene that asked for 100,000
//! particles on a software rasteriser would spend the first seconds building
//! them before the first measurement even existed; starting at [`FIRST_TIER`]
//! and climbing means the first frame is drawn at once and the number is found
//! while the thing is running.
//!
//! # What is not here, and why
//!
//! No GPU compute and no instanced draw: particles are entities with a shared
//! mesh, moved by a system. That is the honest version of this plugin at this
//! point — it is what makes the tiering measurable — and it is also its ceiling:
//! an instanced field would draw the same 100,000 for a fraction of the cost, and
//! that is a different piece of work (M2's GPU compute lane), not a variable to
//! tune here.

#![forbid(unsafe_code)]

use bevy::app::App;
use bevy::asset::Handle;
use bevy::ecs::prelude::{ChildOf, Commands, Component, Entity, Query, Res};
use bevy::mesh::Mesh3d;
use bevy::pbr::{MeshMaterial3d, StandardMaterial};
use bevy::prelude::{Assets, Color, Cuboid, Mesh, Transform, Vec3, Visibility};
use bevy::time::Time;
use midori_plugin::{
    MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneClock, SceneNode,
    ScenePlugin, bundled_manifest, parse_config,
};
use serde::Deserialize;

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// How many particles a field starts with, before anything has been measured.
///
/// Small on purpose: the first frame has to be drawn to be measured, and a scene
/// that asked for a hundred thousand would spend seconds building them before the
/// first measurement existed.
pub const FIRST_TIER: usize = 2_048;

/// The fewest particles a field will thin itself to. A field of four is not a
/// field, and a scene that asked for a swarm should keep looking like one.
pub const FLOOR: usize = 64;

/// The most particles one field may ask for.
pub const CEILING: usize = 1_000_000;

/// How much a frame may cost, in milliseconds, before the field thins.
pub const DEFAULT_BUDGET: f64 = 40.0;

/// The configuration of a `particles.field`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldConfig {
    /// How many particles the document would like.
    pub count: usize,
    /// The box the field fills, in world units.
    #[serde(default = "spread_default")]
    pub spread: [f32; 3],
    /// The edge of one particle, in world units.
    #[serde(default = "size_default")]
    pub size: f32,
    /// Their colour.
    #[serde(default = "color_default")]
    pub color: String,
    /// How fast they move, in world units per second.
    #[serde(default = "speed_default")]
    pub speed: f32,
    /// The seed their places and phases come from: the same seed is the same
    /// field, which is what makes a still of it a still of *that* field.
    #[serde(default)]
    pub seed: u64,
    /// What a frame may cost before the field thins, in milliseconds.
    #[serde(default = "budget_default")]
    pub budget_millis: f64,
    /// Draw exactly this many and never adapt.
    ///
    /// A field that adapts is machine-dependent **by design** — that is the whole
    /// point of it — so two runs of the same scene at the same instant are not
    /// the same picture if their frames differed (measured). A still that has to
    /// be reproducible asks for `fixed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed: Option<usize>,
}

fn spread_default() -> [f32; 3] {
    [6.0, 3.0, 6.0]
}

fn size_default() -> f32 {
    0.04
}

fn color_default() -> String {
    "#58a6ff".to_owned()
}

fn speed_default() -> f32 {
    0.6
}

fn budget_default() -> f64 {
    DEFAULT_BUDGET
}

impl FieldConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.count == 0 {
            return Err(MountError::config(
                node,
                "`count` needs at least one particle",
            ));
        }
        if self.count > CEILING {
            return Err(MountError::config(
                node,
                format!(
                    "`count` is {}; one field holds at most {CEILING}",
                    self.count
                ),
            ));
        }
        for (axis, value) in ["x", "y", "z"].iter().zip(self.spread) {
            if !value.is_finite() || value < 0.0 {
                return Err(MountError::config(
                    node,
                    format!("`spread` {axis} is {value}, and a spread is zero or more"),
                ));
            }
        }
        if !self.size.is_finite() || self.size <= 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`size` is {}, and a particle has a size above zero",
                    self.size
                ),
            ));
        }
        if !self.speed.is_finite() || self.speed < 0.0 {
            return Err(MountError::config(
                node,
                format!("`speed` is {}, and a speed is zero or more", self.speed),
            ));
        }
        if parse_color(&self.color).is_none() {
            return Err(MountError::config(
                node,
                format!(
                    "`color` is `{}`, which is not a `#rrggbb` colour",
                    self.color
                ),
            ));
        }
        if let Some(fixed) = self.fixed
            && (fixed == 0 || fixed > CEILING)
        {
            return Err(MountError::config(
                node,
                format!("`fixed` is {fixed}; a field holds 1 to {CEILING} particles"),
            ));
        }
        if !self.budget_millis.is_finite() || self.budget_millis <= 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`budget_millis` is {}, and a budget is a positive number of milliseconds",
                    self.budget_millis
                ),
            ));
        }
        Ok(())
    }
}

/// Parses `#rrggbb` into its three channels.
pub fn parse_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.strip_prefix('#')?;
    if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let channel = |at: usize| u8::from_str_radix(&hex[at..at + 2], 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

/// What a field is doing: what was asked for, what is drawn, and the budget the
/// decision is made against.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct Field {
    /// What the document asked for.
    pub requested: usize,
    /// How many are in the world now.
    pub drawn: usize,
    /// The box they fill.
    pub spread: [f32; 3],
    /// One particle's edge.
    pub size: f32,
    /// Their colour, as three channels.
    pub color: [u8; 3],
    /// How fast they move.
    pub speed: f32,
    /// The seed their places come from.
    pub seed: u64,
    /// What a frame may cost before the field thins.
    pub budget_millis: f64,
    /// How many times the population has been changed, so a run can say whether
    /// it ever had to think about it.
    pub adjustments: u32,
    /// The population before the last change, for a report.
    pub previous: usize,
    /// Whether the field finds its own number by measuring, or draws what it was
    /// told. A fixed field is the one that can be reproduced.
    pub adaptive: bool,
}

/// One particle: which of the field it is, so its place is a function of the seed
/// and the clock rather than of the order it happened to be spawned in.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Particle {
    /// Its index in the field.
    pub index: u32,
}

/// What a mounted field needs to draw: the mesh and the material, shared by every
/// particle of the field.
#[derive(Component, Debug, Clone)]
pub struct Look {
    /// The mesh every particle shares.
    pub mesh: Handle<Mesh>,
    /// The material every particle shares.
    pub material: Handle<StandardMaterial>,
}

impl Look {
    /// The handles a mount makes, or `None` in a world without asset collections
    /// — a unit test's world. Particles are still spawned there, without a mesh,
    /// so the population logic is testable without a renderer; the picture is
    /// what the still lane is for.
    fn of(ctx: &mut MountCtx<'_, '_>, config: &FieldConfig, color: [u8; 3]) -> Option<Self> {
        let size = config.size;
        ctx.world_scope(|world| {
            // Both collections are asked for one at a time: a world may have
            // neither (a unit test's) or either, and holding two mutable
            // borrows of the same world is not a thing Rust allows.
            let mesh = world
                .get_resource_mut::<Assets<Mesh>>()?
                .add(Cuboid::new(size, size, size));
            let material =
                world
                    .get_resource_mut::<Assets<StandardMaterial>>()?
                    .add(StandardMaterial {
                        base_color: Color::srgb_u8(color[0], color[1], color[2]),
                        // Unlit: a particle is a speck of light, not a surface, and
                        // a lit speck would be a different colour depending on
                        // where the sun happens to be.
                        unlit: true,
                        ..Default::default()
                    });
            Some(Self { mesh, material })
        })
    }

    /// The two components a particle needs to be drawn.
    fn parts(&self) -> (Mesh3d, MeshMaterial3d<StandardMaterial>) {
        (
            Mesh3d(self.mesh.clone()),
            MeshMaterial3d(self.material.clone()),
        )
    }
}

/// The population a field should have next, given the frame it just had.
///
/// A pure function, because it is the whole of the "automatic" claim and a claim
/// that cannot be tested without a GPU is not one that can be trusted: the dead
/// band between `0.6` and `1.5` of the budget is what stops two populations from
/// flapping.
pub fn next_population(
    drawn: usize,
    requested: usize,
    frame_millis: f64,
    budget_millis: f64,
) -> usize {
    if !frame_millis.is_finite() || frame_millis <= 0.0 || budget_millis <= 0.0 {
        return drawn.min(requested);
    }
    if frame_millis > budget_millis * 1.5 {
        // Late: halve, but never below the floor and never above what was asked.
        (drawn / 2).max(FLOOR).min(requested)
    } else if frame_millis < budget_millis * 0.6 && drawn < requested {
        // Early: grow by half again, up to what was asked for.
        (drawn + drawn / 2).max(drawn + 1).min(requested)
    } else {
        drawn
    }
}

/// The place a particle stands at `seconds`, as a function of its index and the
/// field's seed.
///
/// Deterministic and stateless: nothing is integrated frame by frame, so a still
/// of second three is the picture of second three, and the same seed gives the
/// same field on every machine that runs it.
pub fn place(index: u32, seed: u64, spread: [f32; 3], seconds: f64) -> Vec3 {
    let (a, b, c) = hash3(seed, index);
    let phase = a * std::f64::consts::TAU;
    let wobble = (seconds * 0.7 + phase).sin() as f32;
    Vec3::new(
        ((a - 0.5) as f32).mul_add(spread[0], wobble * 0.05 * spread[0]),
        ((c - 0.5) as f32 * 0.5).mul_add(spread[1], wobble * 0.05 * spread[1]),
        ((b - 0.5) as f32).mul_add(spread[2], wobble * 0.05 * spread[2]),
    )
}

/// Three numbers in `[0, 1)` from a seed and an index, by a mixing hash — the same
/// inputs give the same three, on every machine, for ever.
fn hash3(seed: u64, index: u32) -> (f64, f64, f64) {
    let mixed = |salt: u64| -> f64 {
        let mut x = seed ^ (u64::from(index).wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ salt;
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^= x >> 31;
        (x >> 11) as f64 / (1u64 << 53) as f64
    };
    (mixed(0xA5A5_A5A5), mixed(0x5A5A_5A5A), mixed(0x3C3C_3C3C))
}

/// The plugin: `particles.field`.
pub struct ParticlesPlugin {
    manifest: PluginManifest,
}

impl Default for ParticlesPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ParticlesPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for ParticlesPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            "particles.field" => {
                let config = parse_config::<FieldConfig>(node)?;
                config.check(node)?;
                // `check` has just refused anything that is not a colour, so
                // this is the same value it looked at — but it is still an
                // answer this function has to make, not an assumption to panic
                // on if the check is ever changed.
                let Some(color) = parse_color(&config.color) else {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`color` is `{}`, which is not a `#rrggbb` colour",
                            config.color
                        ),
                    ));
                };
                // The first tier is drawn now; the rest is the machine's
                // question, answered a frame at a time.
                // A field with a `fixed` count draws exactly that and never
                // adapts; one without starts at the first tier and finds its
                // number by measuring.
                let first = match config.fixed {
                    Some(fixed) => fixed,
                    None => FIRST_TIER.min(config.count).max(FLOOR.min(config.count)),
                };
                let look = Look::of(ctx, &config, color);
                let size = config.size;
                ctx.insert(Field {
                    requested: config.fixed.unwrap_or(config.count),
                    drawn: first,
                    spread: config.spread,
                    size,
                    color,
                    speed: config.speed,
                    seed: config.seed,
                    budget_millis: config.budget_millis,
                    adjustments: 0,
                    previous: 0,
                    adaptive: config.fixed.is_none(),
                });
                if let Some(look) = &look {
                    ctx.insert(look.clone());
                }
                // The field node must carry a `Visibility`, or its particles
                // inherit nothing: Bevy writes one `warning[B0004]` per particle
                // ("a parent without InheritedVisibility"), and hiding the field
                // would hide none of its children. Measured: exactly 2,048
                // warnings for a three-frame run of `hundred.toml`, and exactly
                // 100,000 for the eager one — one per particle.
                ctx.insert(Visibility::default());
                ctx.with_children(|spawner| {
                    for index in 0..first as u32 {
                        let mut particle = spawner
                            .spawn((Particle { index }, Transform::from_scale(Vec3::splat(size))));
                        if let Some(look) = &look {
                            let (mesh, material) = look.parts();
                            particle.insert((mesh, material));
                        }
                    }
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
            // The population is a property of the machine, not of the node: it
            // would be wrong to reset it when a colour changes. Growing and
            // thinning are entity work, so any change to a field is a mount —
            // cheap, because a field owns nothing but its particles.
            "particles.field" => {
                let config = parse_config::<FieldConfig>(now)?;
                config.check(now)?;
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
        app.add_systems(
            bevy::app::Update,
            bevy::ecs::schedule::IntoScheduleConfigs::chain((adjust_population, move_particles)),
        );
    }
}

/// Thins or grows every field to what the frame it just had can afford.
///
/// Growing and thinning are entity work, so they happen here rather than in the
/// mount: the number is a measurement, and a measurement needs frames.
fn adjust_population(
    // A world without `DefaultPlugins` has no `Time` — and this system is added
    // by the plugin, which is added to those worlds too. Without a clock there
    // is no frame to be late, so nothing is adjusted and the field keeps the
    // first tier it was mounted with.
    //
    // NOTE(clock-split): this reads `Time::delta_secs()` — the wall between
    // frames — while `move_particles` in the same plugin reads `SceneClock`. The
    // budget is a *host-cost* measurement (how long a frame took on this
    // machine), so it deliberately follows the wall; the *motion* follows the
    // scene's clock so a still of second three is reproducible. Recorded after a
    // review asked why the two systems in one plugin read different clocks.
    time: Option<Res<Time>>,
    mut fields: Query<(Entity, &mut Field, Option<&Look>)>,
    particles: Query<(Entity, &Particle, &ChildOf)>,
    mut commands: Commands,
) {
    let Some(time) = time else {
        return;
    };
    let frame_millis = f64::from(time.delta_secs()) * 1000.0;
    for (entity, mut field, look) in fields.iter_mut() {
        // A field that asked for a fixed number measures nothing: it was asked
        // for a picture, not for a verdict about the machine.
        if !field.adaptive {
            continue;
        }
        let wanted = next_population(
            field.drawn,
            field.requested,
            frame_millis,
            field.budget_millis,
        );
        if wanted == field.drawn {
            continue;
        }
        // Which particles this field owns: the ones under it, in index order, so
        // a field that thins keeps a stable subset rather than a random one — a
        // random subset would make two runs of the same scene two different
        // pictures, and this engine's stills are reproducible.
        let mut mine: Vec<(u32, Entity)> = particles
            .iter()
            .filter(|(_, _, parent)| parent.parent() == entity)
            .map(|(particle, index, _)| (index.index, particle))
            .collect();
        mine.sort_unstable_by_key(|(index, _)| *index);
        let have = mine.len();
        if wanted > have {
            let size = field.size;
            for index in have..wanted {
                let mut spawned = commands.spawn((
                    Particle {
                        index: index as u32,
                    },
                    ChildOf(entity),
                    Transform::from_scale(Vec3::splat(size)),
                ));
                if let Some(look) = look {
                    spawned.insert((
                        Mesh3d(look.mesh.clone()),
                        MeshMaterial3d(look.material.clone()),
                    ));
                }
            }
        } else {
            for (_, surplus) in mine.into_iter().skip(wanted) {
                commands.entity(surplus).despawn();
            }
        }
        field.previous = field.drawn;
        field.drawn = wanted;
        field.adjustments += 1;
    }
}

/// Moves every particle to where the clock says it stands.
fn move_particles(
    // The scene's own clock, not the wall's: a still of second three is the
    // picture of second three, and the same field on every machine.
    clock: Option<Res<SceneClock>>,
    fields: Query<&Field>,
    mut particles: Query<(&Particle, &ChildOf, &mut Transform)>,
) {
    let Some(clock) = clock else {
        return;
    };
    let seconds = clock.seconds;
    for (particle, parent, mut transform) in particles.iter_mut() {
        let Ok(field) = fields.get(parent.parent()) else {
            continue;
        };
        // `speed` is how fast the field moves, so it scales the clock the places
        // are asked for at — not the places themselves, which would stretch the
        // box instead of moving the particles.
        transform.translation = place(
            particle.index,
            field.seed,
            field.spread,
            seconds * f64::from(field.speed),
        );
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use midori_plugin::SceneDocument;

    fn scene(text: &str) -> SceneDocument {
        SceneDocument::parse(text).unwrap()
    }

    fn field(config: &str) -> SceneDocument {
        scene(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"swarm\"\nkind = \"particles.field\"\n[nodes.config]\n{config}\n"
        ))
    }

    #[test]
    fn a_field_thins_when_a_frame_is_late_and_grows_when_it_is_early() {
        // Late: halve, but never below the floor.
        assert_eq!(next_population(10_000, 10_000, 100.0, 40.0), 5_000);
        assert_eq!(next_population(80, 10_000, 100.0, 40.0), FLOOR);
        assert_eq!(
            next_population(4, 10_000, 100.0, 40.0),
            FLOOR,
            "never below the floor"
        );
        // Early: grow by half again, up to what was asked for.
        assert_eq!(next_population(1_000, 10_000, 10.0, 40.0), 1_500);
        assert_eq!(
            next_population(9_000, 10_000, 10.0, 40.0),
            10_000,
            "never past the ask"
        );
        assert_eq!(
            next_population(10_000, 10_000, 10.0, 40.0),
            10_000,
            "already there"
        );
        // In the dead band nothing happens — which is what stops the flapping.
        for millis in [24.0, 30.0, 40.0, 59.0] {
            assert_eq!(
                next_population(5_000, 10_000, millis, 40.0),
                5_000,
                "{millis} ms"
            );
        }
        // And the boundaries themselves are in the band, not outside it.
        assert_eq!(
            next_population(5_000, 10_000, 60.0, 40.0),
            5_000,
            "exactly 1.5x"
        );
        assert_eq!(
            next_population(5_000, 10_000, 24.0, 40.0),
            5_000,
            "exactly 0.6x"
        );
        // Nonsense in is not a panic and not a change.
        assert_eq!(next_population(5_000, 10_000, f64::NAN, 40.0), 5_000);
        assert_eq!(next_population(5_000, 10_000, 0.0, 40.0), 5_000);
        assert_eq!(next_population(5_000, 10_000, 100.0, 0.0), 5_000);
    }

    #[test]
    fn the_same_seed_gives_the_same_field_and_a_different_one_does_not() {
        let first = place(7, 3, [6.0, 3.0, 6.0], 1.5);
        let again = place(7, 3, [6.0, 3.0, 6.0], 1.5);
        assert_eq!(
            first, again,
            "stateless: the same question has the same answer"
        );
        let other = place(8, 3, [6.0, 3.0, 6.0], 1.5);
        assert_ne!(first, other, "a different index is a different particle");
        let reseeded = place(7, 4, [6.0, 3.0, 6.0], 1.5);
        assert_ne!(first, reseeded, "a different seed is a different field");
        // Every particle is inside the box it was given (with room for the
        // wobble), which is what keeps a field a field.
        for index in 0..500u32 {
            let at = place(index, 7, [6.0, 3.0, 6.0], 2.0);
            assert!(at.x.abs() <= 3.4, "{index}: x {}", at.x);
            assert!(at.y.abs() <= 1.7, "{index}: y {}", at.y);
            assert!(at.z.abs() <= 3.4, "{index}: z {}", at.z);
        }
        // And time moves them.
        assert_ne!(
            place(7, 3, [6.0, 3.0, 6.0], 0.0),
            place(7, 3, [6.0, 3.0, 6.0], 1.0)
        );
    }

    #[test]
    fn what_a_document_can_be_wrong_about_is_refused_by_name() {
        for (config, expected) in [
            ("count = 0", "at least one particle"),
            ("count = 2000000", "one field holds at most"),
            (
                "count = 10\nspread = [-1.0, 1.0, 1.0]",
                "a spread is zero or more",
            ),
            ("count = 10\nsize = 0.0", "a size above zero"),
            ("count = 10\nspeed = -1.0", "a speed is zero or more"),
            ("count = 10\ncolor = \"blue\"", "not a `#rrggbb` colour"),
            (
                "count = 10\nbudget_millis = 0.0",
                "a budget is a positive number",
            ),
            ("size = 0.1", "missing field `count`"),
        ] {
            let text = field(config);
            let node = &text.nodes[0];
            let error = match midori_plugin::parse_config::<FieldConfig>(node) {
                Ok(parsed) => parsed.check(node).unwrap_err(),
                Err(error) => error,
            };
            assert!(error.to_string().contains(expected), "{config}: {error}");
        }
    }

    #[test]
    fn a_colour_is_three_channels_and_a_hash() {
        assert_eq!(parse_color("#58a6ff"), Some([0x58, 0xa6, 0xff]));
        assert_eq!(parse_color("58a6ff"), None, "the hash is part of it");
        assert_eq!(parse_color("#58a6f"), None, "six digits");
        assert_eq!(parse_color("#58a6fg"), None, "digits are hex");
        assert_eq!(parse_color("#FFFFFF"), Some([0xff, 0xff, 0xff]));
    }

    #[test]
    fn the_field_actually_grows_when_the_frame_is_fast() {
        // `next_population` had a good table and nothing proved the system ever
        // called it: an independent review put `return;` at the top of
        // `adjust_population` and all five tests stayed green while the real
        // binary drew the same 2,475 particles for sixty frames.
        //
        // This runs the system in a world with a field and a fast clock, and
        // counts the particles it leaves behind.
        use bevy::app::App;
        let mut app = App::new();
        app.init_resource::<Time>()
            .add_systems(bevy::app::Update, (adjust_population, move_particles));
        // A fast frame: one sixtieth of a second, well under the budget's
        // lower band for a 40 ms budget.
        app.world_mut()
            .resource_mut::<Time>()
            .advance_by(std::time::Duration::from_secs_f64(1.0 / 60.0));
        let field = app
            .world_mut()
            .spawn(Field {
                requested: 4_000,
                drawn: 1_000,
                spread: [6.0, 3.0, 6.0],
                size: 0.05,
                color: [0x58, 0xa6, 0xff],
                speed: 0.6,
                seed: 7,
                budget_millis: 40.0,
                adjustments: 0,
                previous: 0,
                adaptive: true,
            })
            .id();
        for index in 0..1_000u32 {
            app.world_mut().spawn((
                Particle { index },
                ChildOf(field),
                Transform::from_scale(Vec3::splat(0.05)),
            ));
        }
        for _ in 0..4 {
            app.update();
        }
        let grown = app
            .world_mut()
            .query::<&Particle>()
            .iter(app.world())
            .count();
        assert!(
            grown > 1_000,
            "a fast frame grows the field: {grown} particles after four frames"
        );
        let drawn = app.world().get::<Field>(field).unwrap().drawn;
        assert!(drawn > 1_000, "and the field says so: drawn {drawn}");
    }

    #[test]
    fn the_manifest_is_valid_and_the_code_implements_what_it_declares() {
        let plugin = ParticlesPlugin::new();
        plugin.manifest().validate().unwrap();
        assert_eq!(plugin.manifest().id, "midori-particles");
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(kinds, ["particles.field"]);
        assert!(plugin.owns("particles.field"));
    }
}
