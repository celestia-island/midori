//! Official plugin: the lights a scene places itself.
//!
//! A three-dimensional scene is lit by the engine's own sun and ambient fill
//! unless the scene says otherwise (`[camera] lights = "scene"`), and that
//! default is the right one for a scene that only wants to show a model. A
//! scene that is *about* its light — a product shot, a rig, anything whose
//! appearance is the point — has to be able to place every light itself. This
//! plugin is that: three kinds, each one light, placed by the node.
//!
//! ```toml
//! [[nodes]]
//! id = "key"
//! kind = "light.directional"
//! [nodes.transform]
//! y = 6.0
//! [nodes.config]
//! look_at = [0.0, 0.0, 0.0]
//! intensity = 1200.0
//! color = "#fff4e0"
//!
//! [[nodes]]
//! id = "fill"
//! kind = "light.ambient"
//! [nodes.config]
//! intensity = 12.0
//!
//! [[nodes]]
//! id = "studio"
//! kind = "light.environment"
//! [nodes.config]
//! preset = "studio"
//! ```
//!
//! # Where a light is
//!
//! Every kind is a world-space node, and the light goes **on the node entity**
//! itself. The dispatcher writes the node's `[transform]` before the plugin
//! runs, so
//!
//! - `light.ambient` and `light.environment` add their component and touch
//!   nothing else — a fill light has no direction, and an environment is
//!   everywhere. Both are then copied where the shader reads them: a fill
//!   into Bevy's one global ambient slot, an environment onto every 3D camera.
//! - `light.directional` *turns* the node: the light shines along the node's
//!   own forward axis (`-Z`, as Bevy's `DirectionalLight` documents), so the
//!   plugin reads the translation the dispatcher wrote, works out the turn
//!   that points that axis at the configuration's `look_at`, and writes back
//!   **only the rotation**. The translation stays the document's, which is
//!   what lets a scene say "stand here, shine there" instead of asking its
//!   author to compute a quaternion.
//!
//! A light node with children is refused: the light's component goes on the
//! node, so a child written under a light would stand in the light's place and
//! inherit the turn the plugin gives it.
//!
//! # The studio environment
//!
//! `light.environment` needs a pair of cubemaps, and a scene document must not
//! have to carry a `.ktx2` for a scene that wants a plain studio look. So the
//! one preset that exists is **generated**, in the shape of three.js's
//! `RoomEnvironment`: a bright ceiling, pale walls — one carrying a much
//! brighter panel, and one more on the ceiling — and a floor that is darker
//! than the walls. That
//! last part is what makes a metal look like metal — a mirror's reflection is
//! only interesting if there is something in it to be reflected, and a flat
//! grey room reflects as flat grey.
//!
//! The image is a cube (six 32×32 layers, `Rgba8UnormSrgb`) with a **complete
//! mip chain**, box-filtered down on the CPU. Bevy samples the specular map at
//! `perceptual_roughness × (mip levels − 1)`
//! (`bevy_pbr-0.20.1/src/light_probe/environment_map.wesl`, `compute_radiances`),
//! so the chain *is* the roughness ladder: one level only would make every
//! surface, rough or not, a mirror. The sampler is
//! `ImageSampler::Descriptor(ImageSamplerDescriptor::linear())`, whose
//! `mipmap_filter` is `Linear` (`bevy_image-0.20.1/src/image.rs`).
//!
//! The same image is used for **both** maps. That is not an approximation this
//! plugin invented: Bevy blurs the specular map into the irradiance map itself
//! (`bevy_pbr-0.20.1/src/light_probe/generate.rs`, the `irradiance_constants`
//! pass, 1,024 samples), and it only does that when the `diffuse_map` handle
//! **is** the `specular_map` handle. Point them at two different images and the
//! second is sampled at mip 0 instead — an unblurred environment as diffuse
//! light, which lights a room like a lamp. So one image, one handle, both
//! fields.
//!
//! The data is checked by the tests: the ceiling is brighter than the walls,
//! and the walls brighter than the floor. A map that is one flat colour would
//! pass a "is it a cube with mips" test and light nothing.
//!
//! # How the environment reaches the picture
//!
//! A `light.environment` node *declares* the environment; the light itself is
//! put on every 3D camera ([`project_environments`]). That is Bevy's *global*
//! environment map — "a global environment map that lights everything visible
//! in the view" (`bevy_pbr-0.20.1/src/light_probe/environment_map.rs`) — the
//! form the official `reflection_probes` example offers as its third mode, and
//! the one that fits a scene-wide environment: nothing has to guess how far a
//! probe reaches.
//!
//! **A world-placed probe lights nothing in this engine.** The other shape —
//! the same component on the node with a `LightProbe` marker and a transform
//! scaled to cover the scene, as that example's first mode does it — was
//! measured on the real binary: the probe is in the camera's visible list and
//! the view holds it with its cubemap, and the metal sphere is black
//! regardless, at `intensity = 1` and at `2000`. The copy on the camera lights
//! it. Why the probe's own path stops there was not found, and is not
//! pretended away: the plugin uses the path that was measured to work.
//!
//! `intensity` is in cd/m², as Bevy's is, and the camera's exposure scales it:
//! at Bevy's default physical exposure a value in the thousands is needed
//! (`2000` lights the sphere to `#e5e5e4`); a scene that sets `exposure = 1.0`
//! lights it with `1`. Measured both ways on `scenes/light/studio.toml`.
//!
//! # Releasing what a node made
//!
//! The studio cubemap is created once and kept in a resource keyed by preset
//! name, so twenty `light.environment` nodes cost one texture. The handle is
//! held for the plugin's lifetime rather than released when its last node goes
//! — the image is tens of kilobytes, and an editor that adds and removes a
//! light a hundred times should not generate it a hundred times.
//!
//! # Validation
//!
//! Everything the plugin cannot use is refused by name with
//! [`MountError::config`]: a `look_at` that is not a point, a `look_at` the
//! node already stands on (the direction would be zero), an intensity that is
//! not a positive finite number, a `shadow_distance` that is not positive, a
//! preset that does not exist, a light node with children. In a world with no
//! `Assets<Image>` — the world `midori validate` mounts into — no texture is
//! generated, and the node is refused or accepted exactly as it would be
//! anywhere else.

#![forbid(unsafe_code)]

use bevy::app::App;
use bevy::asset::{Assets, Handle, RenderAssetUsages};
use bevy::ecs::entity::Entity;
use bevy::ecs::prelude::{Commands, Component, Query, Res, ResMut, Resource, With, Without};
use bevy::ecs::schedule::IntoScheduleConfigs;
use bevy::image::{Image, ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{
    AmbientLight, CascadeShadowConfig, CascadeShadowConfigBuilder, DirectionalLight,
    GlobalAmbientLight, LightProbe, PointLight, RectLight, SpotLight,
};
use bevy::math::Vec3;
use bevy::platform::collections::HashMap;
use bevy::transform::prelude::Transform;
use midori_plugin::values::ColorSpec;
use midori_plugin::{
    HeadlightFill, HemisphereFill, MountCtx, MountError, PlacedLight, PluginManifest, RefreshCtx,
    Refreshed, SceneNode, ScenePlugin, SpotCone, bundled_manifest, parse_config,
};
use serde::Deserialize;

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// How many texels a face of the generated cubemap has, each way.
///
/// 32 is three.js's `RoomEnvironment` size: small enough to generate quickly,
/// large enough that a bright panel survives the mip chain as a highlight
/// rather than an average.
pub const STUDIO_FACE: u32 = 32;

/// Marks the `light.environment` node: the one place a scene's environment is
/// declared. The light itself reaches the picture on the cameras (see
/// [`project_environments`]), so the node is told apart from them by this.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneEnvironment;

/// Which cameras had a scene's environment put on them, and from which node —
/// so that a node which goes away takes its light off them again.
#[derive(Resource, Default, Debug, Clone, PartialEq, Eq)]
pub struct ProjectedEnvironments(Vec<(Entity, Entity)>);

/// The distance, in metres, at which Bevy's shadow cascades stop when a
/// `light.directional` enables shadows and does not say how far.
pub const DEFAULT_SHADOW_DISTANCE: f32 = 100.0;

// ---- the kinds ------------------------------------------------------------

/// The `light.ambient` node whose fill the whole scene is lit by.
///
/// Bevy's shaders read exactly one ambient light, the global slot
/// ([`GlobalAmbientLight`]) — an `AmbientLight` placed anywhere but on the
/// camera does not replace it (`bevy_light-0.20.1/src/ambient_light.rs`: "Inserting
/// an [`AmbientLight`] on a camera will override this default"). So a scene's
/// fill is copied into that slot, and a scene has one: a second `light.ambient`
/// would silently overwrite the first.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneAmbient(pub Entity);

/// The global fill for a colour and an intensity.
fn global_fill(color: bevy::color::Color, intensity: f32) -> GlobalAmbientLight {
    GlobalAmbientLight {
        color,
        brightness: intensity,
        ..GlobalAmbientLight::NONE
    }
}

/// Puts `node`'s fill in the global slot, refusing a second ambient light
/// while the first still stands.
fn fill_the_global_slot(
    node: &SceneNode,
    color: bevy::color::Color,
    intensity: f32,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let entity = ctx.entity();
    ctx.world_scope(|world| {
        if let Some(SceneAmbient(first)) = world.get_resource::<SceneAmbient>()
            && *first != entity
            && world.get::<AmbientLight>(*first).is_some()
        {
            return Err(MountError::config(
                node,
                "a scene has one `light.ambient`: its fill is one global slot, and this \
                 would silently replace the first",
            ));
        }
        world.insert_resource(SceneAmbient(entity));
        world.insert_resource(global_fill(color, intensity));
        Ok(())
    })
}

/// What `light.ambient` produces: a uniform fill over the whole scene.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AmbientConfig {
    /// The fill's colour.
    #[serde(default)]
    pub color: ColorSpec,
    /// How bright it is, as a multiplier of the colour.
    #[serde(default = "unit_intensity")]
    pub intensity: f32,
}

/// What `light.directional` produces: parallel light from a point, in one
/// direction, like the sun.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectionalConfig {
    /// The point the light shines at. Required: a sun with no target is a
    /// direction the document forgot to write, and guessing one is worse than
    /// saying so.
    pub look_at: [f32; 3],
    /// The light's colour.
    #[serde(default)]
    pub color: ColorSpec,
    /// Illuminance in lux: how much light falls on a surface facing it.
    #[serde(default = "unit_intensity")]
    pub intensity: f32,
    /// Whether this light casts shadows.
    #[serde(default)]
    pub shadows: bool,
    /// How far, in metres, the shadows reach; `shadows = true` only. Bevy's
    /// default cascade setup covers 150 m; a scene whose subject is 3 m across
    /// pays for all of it in texel density, which is why it can say how much
    /// it needs.
    #[serde(default)]
    pub shadow_distance: Option<f32>,
}

/// What `light.environment` produces, reflected by everything: one of a
/// studio room (`preset`) or an equirectangular image (`image`) — three.js's
/// `scene.environment`, which 91 of its examples set. Exactly one of the two.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentConfig {
    /// Which environment. One exists so far: `"studio"`.
    #[serde(default)]
    pub preset: Option<String>,
    /// An equirectangular image (2:1), `.hdr` or 8-bit, relative to the scene.
    /// Its cube is resampled on the CPU and the mip chain stands in for the
    /// prefiltered roughness ladder; see [`equirect_to_room`].
    #[serde(default)]
    pub image: Option<String>,
    /// Six cube-face files in three.js's `CubeTextureLoader` order (+x, -x,
    /// +y, -y, +z, -z), stitched into one equirectangular image first.
    #[serde(default)]
    pub faces: Option<[String; 6]>,
    /// How bright the room's light is, in Bevy's units of reflected radiance.
    #[serde(default = "unit_intensity")]
    pub intensity: f32,
}

/// The default intensity: the colour, as written, and no more.
fn unit_intensity() -> f32 {
    1.0
}

/// A number as a refusal should write it.
///
/// `{value}` on an `f32` drops the fraction, so a `0.0` in a document would be
/// reported back as a `0` the author never wrote. `{:?}` keeps `0.0`, `-3.0`
/// and `NaN`, which is what is actually wrong.
fn number(value: f32) -> String {
    format!("{value:?}")
}

// ---- the plugin -----------------------------------------------------------

/// The plugin: `light.ambient`, `light.directional`, `light.environment`.
pub struct LightPlugin {
    manifest: PluginManifest,
}

impl Default for LightPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl LightPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for LightPlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        // The components go on the node, so nothing may hang under it (see the
        // module docs). Checked for every kind, before any of them is built.
        no_children(node)?;
        match node.kind.as_str() {
            "light.ambient" => {
                let config: AmbientConfig = parse_config(node)?;
                let intensity = intensity_of(config.intensity, node)?;
                ctx.insert(AmbientLight {
                    color: config.color.color(),
                    brightness: intensity,
                    ..Default::default()
                });
                fill_the_global_slot(node, config.color.color(), intensity, ctx)
            }
            "light.point" => mount_point(parse_config(node)?, node, ctx),
            "light.spot" => mount_spot(parse_config(node)?, node, ctx),
            "light.rect" => mount_rect(parse_config(node)?, node, ctx),
            "light.hemisphere" => mount_hemisphere(parse_config(node)?, node, ctx),
            "light.headlight" => mount_headlight(parse_config(node)?, node, ctx),
            "light.directional" => mount_directional(parse_config(node)?, node, ctx),
            "light.environment" => mount_environment(parse_config(node)?, node, ctx),
            other => Err(MountError::config(
                node,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    /// A refresh answers for the kinds that can change where they stand. An
    /// environment's preset is a texture, so that is mounted again. Every sun
    /// change is mounted again too: the live pixel session measured that
    /// replacing its components in place updated the main-world transform but
    /// left the rendered light unchanged. A fill and an environment's
    /// brightness are numbers on components and change in place.
    fn refresh(
        &self,
        was: &SceneNode,
        now: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        no_children(now)?;
        match now.kind.as_str() {
            "light.ambient" => {
                let config: AmbientConfig = parse_config(now)?;
                let intensity = intensity_of(config.intensity, now)?;
                ctx.insert(AmbientLight {
                    color: config.color.color(),
                    brightness: intensity,
                    ..Default::default()
                });
                // The node already holds the slot (a refresh never moves it).
                ctx.world_scope(|world| {
                    world.insert_resource(global_fill(config.color.color(), intensity))
                });
                Ok(Refreshed::Applied)
            }
            "light.directional" => {
                // Validate everything before the engine takes the old light
                // out: `NeedsMount` is not permission to lose a good scene on
                // the way to refusing a bad edit.
                let config: DirectionalConfig = parse_config(now)?;
                intensity_of(config.intensity, now)?;
                let target = finite_look_at(&config.look_at, now)?;
                let entity = ctx.entity();
                let placed = ctx
                    .world_scope(|world| {
                        world
                            .get::<Transform>(entity)
                            .map(|transform| transform.translation)
                    })
                    .unwrap_or(Vec3::ZERO);
                directional_turn(placed, target, now)?;
                if config.shadows {
                    cascade_distance(config.shadow_distance, now)?;
                }
                Ok(Refreshed::NeedsMount)
            }
            "light.environment" => {
                let config: EnvironmentConfig = parse_config(now)?;
                let before: EnvironmentConfig = parse_config(was)?;
                // Which environment it is is a texture: changing it is a mount
                // again. Its brightness is a number on the component.
                if config.preset != before.preset
                    || config.image != before.image
                    || config.faces != before.faces
                {
                    return Ok(Refreshed::NeedsMount);
                }
                let intensity = intensity_of(config.intensity, now)?;
                // The studio's cubemap is remembered by preset; an image's is
                // not, and its node is still loading — that one mounts again.
                let Some(preset) = config.preset.clone() else {
                    return Ok(Refreshed::NeedsMount);
                };
                let known = ctx.world_scope(|world| {
                    world
                        .get_resource::<EnvironmentImages>()
                        .and_then(|images| images.get(&preset).cloned())
                });
                let Some(handle) = known else {
                    // No texture was ever made — a world with no images — so
                    // there is nothing here to change.
                    return Ok(Refreshed::NeedsMount);
                };
                match environment_light(handle, intensity, false) {
                    EnvironmentLight::Generated(light) => {
                        ctx.insert(light);
                    }
                    EnvironmentLight::PreFiltered(light) => {
                        ctx.insert(light);
                    }
                }
                ctx.insert(LightProbe::new());
                Ok(Refreshed::Applied)
            }
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn build(&self, app: &mut App) {
        app.init_resource::<EnvironmentImages>()
            .init_resource::<ProjectedEnvironments>()
            // Before the frame is extracted: a camera mounted this frame is
            // shown its environment this frame.
            .add_systems(
                bevy::app::PostUpdate,
                finish_environments.before(project_environments),
            )
            .add_systems(bevy::app::PostUpdate, project_environments);
    }
}

/// The `light.environment` node a scene has, when it has one.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
struct SceneEnvironmentOf(Entity);

/// Whether two environments are the same picture at the same brightness.
fn same_environment(a: &SceneCarried, b: &SceneCarried) -> bool {
    match (a, b) {
        (SceneCarried::Generated(a), SceneCarried::Generated(b)) => {
            a.environment_map == b.environment_map && a.intensity.to_bits() == b.intensity.to_bits()
        }
        (SceneCarried::PreFiltered(a), SceneCarried::PreFiltered(b)) => {
            a.diffuse_map == b.diffuse_map
                && a.specular_map == b.specular_map
                && a.intensity.to_bits() == b.intensity.to_bits()
        }
        _ => false,
    }
}

/// What a query sees of an environment: the generated one or the pre-filtered
/// one, whichever is present.
type EnvironmentParts<'a> = (
    Option<&'a bevy::light::GeneratedEnvironmentMapLight>,
    Option<&'a bevy::light::EnvironmentMapLight>,
);

/// The environment a camera carries, either shape.
#[derive(Clone)]
pub enum SceneCarried {
    /// A generated one (a sky).
    Generated(bevy::light::GeneratedEnvironmentMapLight),
    /// A pre-filtered one (the studio preset).
    PreFiltered(bevy::light::EnvironmentMapLight),
}

/// Puts the scene's environment on every 3D camera, and takes it off again
/// when the node that declared it goes away.
///
/// This is Bevy's *global* environment map: "a global environment map that
/// lights everything visible in the view" (`EnvironmentMapViewLightProbeInfo`,
/// `bevy_pbr-0.20.1/src/light_probe/environment_map.rs`) — the component on the
/// camera, which the view reads directly. Measured on the real binary: with it
/// a metal sphere reflects the room (ceiling bright, floor dark, a horizon
/// between), and without it the same sphere is black.
fn project_environments(
    mut commands: Commands,
    mut projected: ResMut<ProjectedEnvironments>,
    environments: Query<(Entity, EnvironmentParts), With<SceneEnvironment>>,
    cameras: Query<(Entity, EnvironmentParts), With<bevy::camera::Camera3d>>,
) {
    let carried_of = |generated: Option<&bevy::light::GeneratedEnvironmentMapLight>,
                      pre: Option<&bevy::light::EnvironmentMapLight>|
     -> Option<SceneCarried> {
        generated
            .cloned()
            .map(SceneCarried::Generated)
            .or_else(|| pre.cloned().map(SceneCarried::PreFiltered))
    };
    let cameras: Vec<(Entity, Option<SceneCarried>)> = cameras
        .iter()
        .map(|(camera, (generated, pre))| (camera, carried_of(generated, pre)))
        .collect();
    let scene_environment = environments
        .iter()
        .next()
        .and_then(|(node, (generated, pre))| carried_of(generated, pre).map(|light| (node, light)));
    // Off first: a node that went away must not leave its light behind for a
    // frame, and a camera that already carries the same environment is not
    // touched.
    let stale: Vec<Entity> = projected
        .0
        .iter()
        // Stale is everything the scene no longer declares: another node's,
        // or nobody's once the node is gone.
        .filter(|(_, node)| !matches!(scene_environment, Some((current, _)) if current == *node))
        .map(|(camera, _)| *camera)
        .collect();
    for camera in stale {
        if let Ok(mut target) = commands.get_entity(camera) {
            target.remove::<(
                bevy::light::EnvironmentMapLight,
                bevy::light::GeneratedEnvironmentMapLight,
                bevy::light::LightProbe,
            )>();
        }
        projected.0.retain(|(c, _)| *c != camera);
    }
    let Some((node, light)) = scene_environment else {
        return;
    };
    for (camera, carried) in cameras {
        if carried
            .as_ref()
            .is_some_and(|carried| same_environment(carried, &light))
        {
            continue;
        }
        let Ok(mut target) = commands.get_entity(camera) else {
            continue;
        };
        target.insert(bevy::light::LightProbe::default());
        match light.clone() {
            SceneCarried::Generated(generated) => {
                target.insert(generated);
            }
            SceneCarried::PreFiltered(pre) => {
                target.insert(pre);
            }
        }
        if !projected.0.iter().any(|(c, _)| *c == camera) {
            projected.0.push((camera, node));
        }
    }
}

// ---- validation shared by the kinds ---------------------------------------

/// Refuses a light node that has something written under it.
fn no_children(node: &SceneNode) -> Result<(), MountError> {
    match node.children.first() {
        Some(child) => Err(MountError::config(
            node,
            format!(
                "a light has nothing under it: the light is placed on this node, and node `{}` \
                 written under it would stand in the light's place",
                child.id
            ),
        )),
        None => Ok(()),
    }
}

/// `value` as a light's intensity, or the reason it is not one.
fn intensity_of(value: f32, node: &SceneNode) -> Result<f32, MountError> {
    if value.is_finite() && value > 0.0 {
        Ok(value)
    } else {
        Err(MountError::config(
            node,
            format!(
                "`intensity` must be a positive number, not {}",
                number(value)
            ),
        ))
    }
}

/// `look_at` as a point, or the reason it is not one.
fn finite_look_at(look_at: &[f32; 3], node: &SceneNode) -> Result<Vec3, MountError> {
    let point = Vec3::from_array(*look_at);
    if point.is_finite() {
        Ok(point)
    } else {
        Err(MountError::config(
            node,
            "`look_at` must be three finite numbers",
        ))
    }
}

/// The refusal for a light told to shine at the point it stands on.
fn where_it_stands(placed: Vec3) -> String {
    format!(
        "`look_at` is where the node already stands ({}, {}, {}), so the light has no direction: \
         move the node, or aim the light somewhere else",
        placed.x, placed.y, placed.z
    )
}

/// How far the shadows reach, or the reason the number is not a distance.
fn cascade_distance(distance: Option<f32>, node: &SceneNode) -> Result<f32, MountError> {
    let distance = distance.unwrap_or(DEFAULT_SHADOW_DISTANCE);
    if distance.is_finite() && distance > 0.0 {
        Ok(distance)
    } else {
        Err(MountError::config(
            node,
            format!(
                "`shadow_distance` must be a positive number of metres, not {}",
                number(distance)
            ),
        ))
    }
}

/// The shadow cascades a directional light covers, out to `distance` metres.
///
/// `CascadeShadowConfigBuilder::build` panics on a maximum distance that is not
/// greater than its own minimum (0.1 m), and on a first cascade whose far bound
/// is not inside the maximum. A scene asking for shadows a centimetre away is
/// not one this engine can draw; the numbers are clamped here so that the
/// builder's panic stays unreachable rather than becoming a crash from a scene
/// file.
fn cascade(distance: f32) -> CascadeShadowConfig {
    let mut builder = CascadeShadowConfigBuilder {
        maximum_distance: distance,
        ..Default::default()
    };
    if builder.first_cascade_far_bound >= builder.maximum_distance {
        builder.first_cascade_far_bound = builder.maximum_distance * 0.5;
    }
    builder.build()
}

// ---- point ----------------------------------------------------------------

/// What `light.point` reads from the document.
#[derive(Debug, Deserialize)]
pub struct PointConfig {
    /// The lamp's colour. Left out means white.
    #[serde(default)]
    pub color: ColorSpec,
    /// Luminous intensity in **candela** — three.js `PointLight`'s unit, and
    /// the one a document names. Bevy wants luminous *power* in lumens, which
    /// is candela times `4π` (a lamp sheds into the whole sphere).
    #[serde(default = "default_point_intensity")]
    pub intensity: f32,
    /// Whether the lamp casts shadows (three.js `PointLight.castShadow`):
    /// a cubemap, six faces. Until round 56 this key did not exist, and a
    /// document that wrote it under `light.point` had it silently dropped —
    /// the spot had it, the point did not.
    #[serde(default)]
    pub shadows: bool,
    /// How far the lamp reaches, in world units — three.js `PointLight.distance`
    /// and Bevy's `PointLight.range`. Left out (or 0) means "no cutoff", which
    /// is Bevy's 20-unit default in *reach* terms but not in three.js's: a lamp
    /// further than 20 units from its subject lights nothing at the default, and
    /// the first probe of an example that puts its lamps 140 units away rendered
    /// black at 50000, 5000 AND 500 candela — the intensity was never the
    /// variable. A written value is used as given; `0.0` keeps Bevy's default
    /// because a zero range means no light at all.
    #[serde(default)]
    pub range: Option<f32>,
    /// The falloff exponent — three.js `PointLight.decay`. Two is the physical
    /// inverse-square and the unwritten default; **zero is no falloff at all**,
    /// a constant irradiance however far the subject sits (the lod example's
    /// `PointLight(0xff2200, 3, 0, 0)` bathes a swarm a thousand units out in
    /// red, which a decay-2 lamp reaches at 1/d² and so lights nothing). With a
    /// written zero and no `range`, the lamp reaches as far as a decay-0 lamp
    /// plausibly can — three.js's `distance = 0` spells the same no-cutoff.
    #[serde(default)]
    pub decay: Option<f32>,
}

/// three.js `PointLight`'s default intensity, one candela.
fn default_point_intensity() -> f32 {
    1.0
}

/// Mounts a lamp: the light on the node, shedding from where the envelope put
/// it. The falloff is Bevy's physical `1 / d²`, which is three.js's
/// `decay = 2` — the same curve, so the two engines agree on brightness.
fn mount_point(
    config: PointConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    let entity = ctx.entity();
    let placed = ctx
        .world_scope(|world| {
            world
                .get::<Transform>(entity)
                .map(|transform| transform.translation)
        })
        .unwrap_or(Vec3::ZERO);
    // The falloff exponent: three.js's `decay`. Two — the physical inverse
    // square — is the unwritten default; zero is no falloff at all, a
    // constant irradiance however far the subject sits. Bevy's own
    // `PointLight` carries no decay field any more (0.20's re-lit lamps are
    // fixed physical falloffs), so the exponent only travels where midori
    // draws the falloff itself: the lit modes' placed lamp. three.js's
    // `distance = 0` spells no-cutoff for such a lamp, so an unwritten range
    // on a decay-0 lamp reaches as far as one plausibly can instead of
    // Bevy's 20-unit default (the lod example's swarm sits a thousand units
    // out and a 20-unit lamp lights nothing of it).
    let decay = config.decay.unwrap_or(2.0);
    let reach = config
        .range
        .filter(|r| *r > 0.0)
        .unwrap_or(if decay == 0.0 { 1.0e6 } else { 20.0 });
    ctx.insert(PointLight {
        color: config.color.color(),
        // candela -> lumens: the sphere is 4π steradians.
        intensity: intensity * std::f32::consts::TAU * 2.0,
        shadow_maps_enabled: config.shadows,
        range: reach,
        ..Default::default()
    });
    // The same lamp for the lit modes, in three.js's units: candela, no
    // cutoff, and the falloff exponent travels with the lamp — the shader
    // draws `1 / max(pow(distance, decay), 0.01)` per placed lamp, so a
    // decay-0 lamp lands as `colour x intensity x N·L`, three.js's own
    // spelling.
    ctx.insert(PlacedLight {
        position: placed,
        color: bevy::color::LinearRgba::from(config.color.color()) * intensity,
        cutoff: 0.0,
        decay,
        shadows: config.shadows,
        spot: None,
    });
    Ok(())
}

// ---- spot -----------------------------------------------------------------

/// What `light.spot` reads from the document.
///
/// The field names are three.js `SpotLight`'s own — `angle` in radians from
/// the axis, `penumbra` the 0..1 softness of the edge, `intensity` in
/// candela — because the parity claim is against three.js's spotlight, and
/// two conversions (document -> three.js -> Bevy) are one more than one.
#[derive(Debug, Deserialize)]
pub struct SpotConfig {
    /// The lamp's colour.
    #[serde(default)]
    pub color: ColorSpec,
    /// Luminous intensity in **candela** — three.js `SpotLight`'s unit.
    #[serde(default = "default_point_intensity")]
    pub intensity: f32,
    /// The cone's angular radius from the axis, in **radians** — three.js
    /// `SpotLight.angle`.
    pub angle: f32,
    /// The 0..1 softness of the cone's edge — three.js `SpotLight.penumbra`.
    #[serde(default)]
    pub penumbra: f32,
    /// The point the lamp shines at, like `light.directional`'s.
    #[serde(default)]
    pub look_at: Option<[f32; 3]>,
    /// Whether the lamp casts shadows. Left out means no shadows, which is
    /// what the point lamp does too.
    #[serde(default)]
    pub shadows: bool,
    /// How far the cone reaches, in world units — three.js `SpotLight.distance`
    /// and Bevy's `SpotLight.range`, the same field `light.point` gained in
    /// round 224 after an example's lamps 140 units out rendered black. Unwritten
    /// or 0 keeps Bevy's default (a zero range lights nothing).
    #[serde(default)]
    pub range: Option<f32>,
}

/// Mounts a spotlight: Bevy's `SpotLight` shines along the entity's -Z, so
/// the node is turned toward `look_at` exactly as the sun is. The cone maps
/// `outer = angle`, `inner = angle · (1 − penumbra)` — penumbra 0 is a hard
/// edge (inner = outer), penumbra 1 fades from the axis.
fn mount_spot(
    config: SpotConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    if !(config.angle.is_finite() && config.angle > 0.0 && config.angle < std::f32::consts::PI) {
        return Err(MountError::config(
            node,
            format!(
                "`angle` must be in radians, strictly inside (0, π), not {}",
                number(config.angle)
            ),
        ));
    }
    if !(config.penumbra.is_finite() && (0.0..=1.0).contains(&config.penumbra)) {
        return Err(MountError::config(
            node,
            format!(
                "`penumbra` must be in [0, 1], not {}",
                number(config.penumbra)
            ),
        ));
    }
    let target = finite_look_at(&config.look_at.unwrap_or([0.0, 0.0, 0.0]), node)?;
    let entity = ctx.entity();
    let placed = ctx
        .world_scope(|world| {
            world
                .get::<Transform>(entity)
                .map(|transform| transform.translation)
        })
        .unwrap_or(Vec3::ZERO);
    let turn = directional_turn(placed, target, node)?;
    ctx.insert(SpotLight {
        color: config.color.color(),
        // candela -> lumens: the sphere is 4π steradians.
        intensity: intensity * std::f32::consts::TAU * 2.0,
        // Reach: the document's `range` when written, else Bevy's default —
        // the same rule `mount_point` follows (a written 0 lights nothing, so
        // it is treated as unwritten).
        range: config.range.filter(|r| *r > 0.0).unwrap_or(20.0),
        // three.js's penumbra 0 is a hard edge — the inner cone is the full
        // cone — and 1 fades from the axis; Bevy attenuates between the two
        // angles, so inner = outer · (1 − penumbra).
        outer_angle: config.angle,
        inner_angle: config.angle * (1.0 - config.penumbra),
        shadow_maps_enabled: config.shadows,
        ..Default::default()
    });
    // Only the rotation, turned in place: the translation the dispatcher
    // wrote is where the lamp stands (see the sun's note).
    ctx.insert(Transform::from_translation(placed).with_rotation(turn));
    // For the lit modes: three.js's cone vocabulary as `WebGLLights` packs it —
    // direction from the target toward the lamp, cone cosine, penumbra cosine.
    let to_light = (placed - target).normalize_or_zero();
    ctx.insert(PlacedLight {
        position: placed,
        color: bevy::color::LinearRgba::from(config.color.color()) * intensity,
        cutoff: 0.0,
        decay: 2.0,
        shadows: config.shadows,
        spot: Some(SpotCone {
            direction: to_light,
            cone_cos: config.angle.cos(),
            penumbra_cos: (config.angle * (1.0 - config.penumbra)).cos(),
        }),
    });
    Ok(())
}

// ---- rect area ------------------------------------------------------------

/// What `light.rect` reads from the document: three.js `RectAreaLight`'s own
/// vocabulary — `width`/`height` of the emitting rectangle, `intensity` in
/// **nits** (cd/m²), the rectangle shining along the node's -Z toward the
/// point it names.
#[derive(Debug, Deserialize)]
pub struct RectConfig {
    /// The face's colour.
    #[serde(default)]
    pub color: ColorSpec,
    /// Luminance of the emitting face in **nits** — three.js `RectAreaLight.intensity`.
    #[serde(default = "default_rect_intensity")]
    pub intensity: f32,
    /// The emitting face's width in metres — three.js `RectAreaLight.width`.
    pub width: f32,
    /// The emitting face's height in metres — three.js `RectAreaLight.height`.
    pub height: f32,
    /// The point the face shines at, like `light.directional`'s; the origin
    /// when left out.
    #[serde(default)]
    pub look_at: Option<[f32; 3]>,
}

fn default_rect_intensity() -> f32 {
    1.0
}

/// Mounts a rectangular area light. three.js gives nits; Bevy wants lumens.
/// For a Lambertian emitter the flux is π × L × A, so the conversion is
/// `intensity × π × width × height` — and the probe (`scenes/threejs/rect-probe`)
/// is what says whether that is right, not this comment.
fn mount_rect(
    config: RectConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    for (name, value) in [("width", config.width), ("height", config.height)] {
        if !(value.is_finite() && value > 0.0) {
            return Err(MountError::config(
                node,
                format!(
                    "`{name}` must be finite and positive, not {}",
                    number(value)
                ),
            ));
        }
    }
    let intensity = intensity_of(config.intensity, node)?;
    let target = finite_look_at(&config.look_at.unwrap_or([0.0, 0.0, 0.0]), node)?;
    let entity = ctx.entity();
    let placed = ctx
        .world_scope(|world| {
            world
                .get::<Transform>(entity)
                .map(|transform| transform.translation)
        })
        .unwrap_or(Vec3::ZERO);
    let turn = directional_turn(placed, target, node)?;
    let area = config.width * config.height;
    ctx.insert(RectLight {
        color: config.color.color(),
        intensity: intensity * std::f32::consts::PI * area,
        width: config.width,
        height: config.height,
        // `range` stays at Bevy's default: a written 0 affects nothing (the
        // trap the point lamp hit in R26).
        ..Default::default()
    });
    // Only the rotation, turned in place: the translation the dispatcher
    // wrote is where the lamp stands (see the sun's note).
    ctx.insert(Transform::from_translation(placed).with_rotation(turn));
    Ok(())
}

// ---- hemisphere -----------------------------------------------------------

/// What `light.hemisphere` reads from the document: three.js
/// `HemisphereLight`'s own vocabulary. The sky's direction is the node's
/// place relative to the origin, as in three.js (the light's `position`).
#[derive(Debug, Deserialize)]
pub struct HemisphereConfig {
    /// The sky colour — three.js `HemisphereLight.color`.
    #[serde(default = "default_hemisphere_sky")]
    pub sky_color: ColorSpec,
    /// The ground colour — three.js `HemisphereLight.groundColor`.
    #[serde(default)]
    pub ground_color: ColorSpec,
    /// Scales both colours — three.js `HemisphereLight.intensity`.
    #[serde(default = "default_hemisphere_intensity")]
    pub intensity: f32,
}

fn default_hemisphere_sky() -> ColorSpec {
    // White is three.js's default sky; `ColorSpec`'s own default is white.
    ColorSpec::default()
}

fn default_hemisphere_intensity() -> f32 {
    1.0
}

/// Mounts a hemisphere light: a resource the lit modes read. One per scene —
/// three.js sums several; a second node here replaces the first, which the
/// probe scenes never need and the PBR path cannot draw either way.
fn mount_hemisphere(
    config: HemisphereConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    let entity = ctx.entity();
    let placed = ctx
        .world_scope(|world| {
            world
                .get::<Transform>(entity)
                .map(|transform| transform.translation)
        })
        .unwrap_or(Vec3::ZERO);
    if placed.length_squared() <= f32::EPSILON {
        return Err(MountError::config(
            node,
            "a hemisphere light needs a place: the sky is in the direction of the node from the origin, and (0, 0, 0) names none",
        ));
    }
    let direction = placed.normalize();
    let sky = bevy::color::LinearRgba::from(config.sky_color.color()) * intensity;
    let ground = bevy::color::LinearRgba::from(config.ground_color.color()) * intensity;
    ctx.world_scope(|world| {
        world.insert_resource(HemisphereFill {
            sky,
            ground,
            direction,
        })
    });
    Ok(())
}

// ---- headlight ------------------------------------------------------------

/// What `light.headlight` reads: three.js's `PointLight(color, intensity, 0, 0)`
/// riding on the camera — a lamp at the eye with no falloff.
#[derive(Debug, Deserialize)]
pub struct HeadlightConfig {
    /// The lamp's colour.
    #[serde(default)]
    pub color: ColorSpec,
    /// Its intensity in three.js's own unit for a decay-0 lamp: the irradiance
    /// a surface facing it receives, before N·L. No conversion — the lit modes
    /// add `colour x intensity x N·L` exactly as three.js does.
    #[serde(default = "default_headlight_intensity")]
    pub intensity: f32,
}

fn default_headlight_intensity() -> f32 {
    1.0
}

/// Mounts the headlight: a resource the lit modes read. The node needs no
/// place — the lamp is wherever the camera is.
fn mount_headlight(
    config: HeadlightConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    let irradiance = bevy::color::LinearRgba::from(config.color.color()) * intensity;
    let _ = node;
    ctx.world_scope(|world| world.insert_resource(HeadlightFill { irradiance }));
    Ok(())
}

// ---- directional ----------------------------------------------------------

/// The sun's aim at mount. Live changes are mounted again (see `refresh`), so
/// there is no second, independent rotation calculation that can drift.
fn directional_turn(
    placed: Vec3,
    target: Vec3,
    node: &SceneNode,
) -> Result<bevy::math::Quat, MountError> {
    let direction = target - placed;
    if direction.length_squared() <= f32::EPSILON {
        return Err(MountError::config(node, where_it_stands(placed)));
    }
    Ok(Transform::from_translation(placed)
        .looking_at(target, Vec3::Y)
        .rotation)
}

fn mount_directional(
    config: DirectionalConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    let target = finite_look_at(&config.look_at, node)?;
    // The place is the dispatcher's: read here, never written.
    let entity = ctx.entity();
    let placed = ctx
        .world_scope(|world| {
            world
                .get::<Transform>(entity)
                .map(|transform| transform.translation)
        })
        .unwrap_or(Vec3::ZERO);
    let turn = directional_turn(placed, target, node)?;
    ctx.insert(DirectionalLight {
        color: config.color.color(),
        illuminance: intensity,
        shadow_maps_enabled: config.shadows,
        ..Default::default()
    });
    if config.shadows {
        ctx.insert(cascade(cascade_distance(config.shadow_distance, node)?));
    }
    // Only the rotation, turned in place: the translation the dispatcher
    // wrote is where the light stands, and it is never written over — not
    // even with its own value. (A world node always carries a `Transform`;
    // the insert below is for a world that mounted the node without one.)
    let turned = ctx.world_scope(|world| {
        world.get_entity_mut(entity).ok().is_some_and(|mut node| {
            match node.get_mut::<Transform>() {
                Some(mut transform) => {
                    transform.rotation = turn;
                    true
                }
                None => false,
            }
        })
    });
    if !turned {
        ctx.insert(Transform::from_rotation(turn));
    }
    Ok(())
}

// ---- environment ----------------------------------------------------------

/// Mounts the environment a node declares: a studio room, or an equirectangular
/// image whose cube is made once the image is in.
///
/// A scene has one environment — it is what every camera is shown — and a
/// second node is a configuration error rather than a quiet replacement.
fn mount_environment(
    config: EnvironmentConfig,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let intensity = intensity_of(config.intensity, node)?;
    let given = [
        config.preset.is_some(),
        config.image.is_some(),
        config.faces.is_some(),
    ]
    .iter()
    .filter(|g| **g)
    .count();
    if given > 1 {
        return Err(MountError::config(
            node,
            "`light.environment` takes a `preset`, an `image` or `faces`, one of them",
        ));
    }
    match (
        config.preset.as_deref(),
        config.image.as_deref(),
        config.faces.as_ref(),
    ) {
        (Some(preset), None, None) => mount_studio(preset, intensity, node, ctx),
        (None, Some(image), None) => mount_equirect(&[image.to_owned()], intensity, node, ctx),
        (None, None, Some(faces)) => mount_equirect(faces, intensity, node, ctx),
        _ => Err(MountError::config(
            node,
            "`light.environment` needs a `preset`, an `image` or `faces`",
        )),
    }
}

/// Whether a scene already has an environment from another node.
fn environment_taken_elsewhere(entity: Entity, world: &bevy::ecs::world::World) -> bool {
    world
        .get_resource::<SceneEnvironmentOf>()
        .is_some_and(|of| of.0 != entity && world.get::<SceneEnvironment>(of.0).is_some())
}

/// The studio room: built on the spot, the one `preset` there is.
fn mount_studio(
    preset: &str,
    intensity: f32,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    if studio(preset).is_none() {
        return Err(MountError::config(
            node,
            format!(
                "`preset` is `{preset}`, which is not an environment this engine has: the presets are \
                 `studio`"
            ),
        ));
    }
    let entity = ctx.entity();
    if ctx.world_scope(|world| environment_taken_elsewhere(entity, world)) {
        return Err(MountError::config(
            node,
            "a scene has one `light.environment`: it is what every camera is shown, and this \
             would silently replace the first",
        ));
    }
    // A world with no image library is a document being checked, not a scene
    // being drawn: the texture is not made and not needed, and the node is
    // mounted without one — as a model is mounted without an asset server.
    //
    // The image goes into the library first, which ends its borrow of the
    // world; only then is the handle remembered.
    let preset = preset.to_owned();
    let known = ctx.world_scope(|world| {
        world
            .get_resource::<EnvironmentImages>()
            .and_then(|images| images.get(&preset).cloned())
    });
    let handle = match known {
        Some(handle) => handle,
        None => {
            let made = ctx.world_scope(|world| {
                let mut library = world.get_resource_mut::<Assets<Image>>()?;
                studio(&preset).map(|room| library.add(room.build()))
            });
            let Some(handle) = made else {
                return Ok(());
            };
            ctx.world_scope(|world| {
                if let Some(mut images) = world.get_resource_mut::<EnvironmentImages>() {
                    images.insert(preset, handle.clone());
                }
            });
            handle
        }
    };
    ctx.world_scope(|world| world.insert_resource(SceneEnvironmentOf(entity)));
    // The node *declares* the environment. A world-placed probe — this same
    // component with a `LightProbe` marker and a transform — was measured to
    // light nothing in this engine (see the module docs); what reaches the
    // picture is the copy [`project_environments`] puts on every 3D camera.
    // The studio is a drawn room whose chain already reads as filtered light.
    ctx.insert(SceneEnvironment);
    match environment_light(handle, intensity, false) {
        EnvironmentLight::Generated(light) => {
            ctx.insert(light);
        }
        EnvironmentLight::PreFiltered(light) => {
            ctx.insert(light);
        }
    }
    Ok(())
}

/// An environment whose source is still loading: one equirectangular image,
/// or six cube faces.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct PendingEnvironment {
    /// What the asset server is loading: the image alone, or the six faces.
    pub source: Vec<Handle<Image>>,
    /// The brightness the document asked for.
    pub intensity: f32,
}

/// The environment as files: one equirectangular image, or six cube faces
/// stitched into one. Loaded through the asset server, its cube made by
/// [`finish_environments`] once every file is in.
fn mount_equirect(
    files: &[String],
    intensity: f32,
    node: &SceneNode,
    ctx: &mut MountCtx<'_, '_>,
) -> Result<(), MountError> {
    let entity = ctx.entity();
    if ctx.world_scope(|world| environment_taken_elsewhere(entity, world)) {
        return Err(MountError::config(
            node,
            "a scene has one `light.environment`: it is what every camera is shown, and this \
             would silently replace the first",
        ));
    }
    // A world with no asset server (a document being checked, a bare test
    // world) mounts nothing: there is nothing to load from.
    let Some(handles) = ctx.world_scope(|world| {
        world
            .get_resource::<bevy::asset::AssetServer>()
            .map(|server| {
                files
                    .iter()
                    .map(|file| server.load(file.clone()))
                    .collect::<Vec<_>>()
            })
    }) else {
        return Ok(());
    };
    ctx.world_scope(|world| world.insert_resource(SceneEnvironmentOf(entity)));
    // Named as scene images, so the still waits for them and a refused load
    // fails the still; the cube is made by `finish_environments`.
    ctx.world_scope(|world| {
        for handle in &handles {
            world.spawn(midori_plugin::SceneImage(handle.clone()));
        }
    });
    ctx.insert(PendingEnvironment {
        source: handles,
        intensity,
    });
    Ok(())
}

/// Turns every loaded environment into one equirectangular image, its cube,
/// and the mounted light — and publishes the image for `envmap` models.
///
/// One equirectangular image is the common shape: a single `image` is one
/// already, six `faces` are stitched into one (three.js's file-cube
/// convention), and the cube every PBR mesh reflects is resampled from it.
/// The image is also what `envmap = true` models mirror (the model plugin
/// reads it as [`midori_plugin::SceneEquirect`]). An 8-bit image becomes the
/// studio-shaped [`Room`] of sRGB bytes; a float one (.hdr) a [`FloatRoom`]
/// that keeps its highlights.
fn finish_environments(
    server: Option<Res<bevy::asset::AssetServer>>,
    images: Option<ResMut<Assets<Image>>>,
    pending: Query<(Entity, &PendingEnvironment), Without<SceneEnvironment>>,
    mut commands: Commands<'_, '_>,
) {
    let (Some(server), Some(mut images)) = (server, images) else {
        return;
    };
    let mut made: Vec<(Entity, Handle<Image>, f32)> = Vec::new();
    for (entity, wait) in pending.iter() {
        let mut loaded: Vec<&Image> = Vec::with_capacity(wait.source.len());
        let mut failed = false;
        for handle in &wait.source {
            match server.load_state(handle.id()) {
                bevy::asset::LoadState::Loaded => {}
                bevy::asset::LoadState::Failed(_) => failed = true,
                _ => {}
            }
            if let Some(image) = images.get(handle) {
                loaded.push(image);
            }
        }
        if failed {
            // The still reports the failure through the scene image; the
            // node simply stays without an environment.
            commands.entity(entity).remove::<PendingEnvironment>();
            continue;
        }
        if loaded.len() != wait.source.len() {
            continue;
        }
        // One image is the equirect already; six faces are stitched.
        let equirect: Option<Image> = match loaded.as_slice() {
            [one] => Some((*one).clone()),
            faces if faces.len() == 6 => {
                let size = faces[0].width();
                fn read(face: &Image, size: u32) -> Option<&[u8]> {
                    let uniform = face.width() == size
                        && face.height() == size
                        && matches!(
                            face.texture_descriptor.format,
                            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb
                                | bevy::render::render_resource::TextureFormat::Rgba8Unorm
                        );
                    if uniform { face.data.as_deref() } else { None }
                }
                let refs: Option<Vec<&[u8]>> = faces.iter().map(|face| read(face, size)).collect();
                let data = refs.and_then(|refs| {
                    let six: [&[u8]; 6] = refs.try_into().ok()?;
                    Some(midori_plugin::faces_to_equirect(six, size as usize))
                });
                match data {
                    Some(data) if size > 0 => {
                        Some(midori_plugin::equirect_image(data, size * 4, size * 2))
                    }
                    _ => {
                        bevy::log::warn!(
                            "midori: the environment's six faces must be equally sized 8-bit images; no environment is mounted"
                        );
                        None
                    }
                }
            }
            _ => None,
        };
        let Some(equirect) = equirect else {
            commands.entity(entity).remove::<PendingEnvironment>();
            continue;
        };
        let cube = equirect_to_room(&equirect).map(|room| room.build());
        let Some(cube) = cube else {
            bevy::log::warn!(
                "midori: the environment image is not an 8-bit sRGB or 32-bit float RGBA image, or its width is not twice its height; no environment is mounted"
            );
            commands.entity(entity).remove::<PendingEnvironment>();
            continue;
        };
        // The sky the mirror reflects is sampled with derivatives: keep the
        // chain, but cap the composed equirect's width so a 1024-face sky
        // does not become a 4096-wide image (four faces wide is what the
        // mirror's derivative expects: one face across its 90 degrees).
        let equirect_handle = images.add(equirect);
        commands.insert_resource(midori_plugin::SceneEquirect(equirect_handle));
        made.push((entity, images.add(cube), wait.intensity));
    }
    for (entity, handle, intensity) in made {
        // A sky: a raw cube, filtered once by the renderer.
        let mut target = commands.entity(entity);
        target.remove::<PendingEnvironment>();
        target.insert(SceneEnvironment);
        if let EnvironmentLight::Generated(light) = environment_light(handle, intensity, true) {
            target.insert(light);
        }
    }
}

/// The cube an equirectangular environment becomes: 8-bit or float, by the
/// image's format. Both build to a cube whose mip chain is the roughness
/// ladder, the shape the studio's is.
#[derive(Debug, Clone, PartialEq)]
pub enum EquirectRoom {
    /// An 8-bit sRGB image (jpg, png): the studio-shaped room.
    EightBit(Room),
    /// A float image (.hdr): values above one kept, as [`FloatRoom`].
    Float(FloatRoom),
}

impl EquirectRoom {
    /// The cube with its mip chain.
    pub fn build(&self) -> Image {
        match self {
            Self::EightBit(room) => room.build(),
            Self::Float(room) => room.build(),
        }
    }
}

/// The face width of an equirectangular environment's cube.
///
/// 256 is where the studio's own faces are: enough texels for a reflected
/// horizon to be a line and not a stair, few enough that the CPU resample
/// of a 1k sky takes a moment and not a minute.
pub const EQUIRECT_FACE: u32 = 256;

/// Resamples an equirectangular image into the six faces of a cube, in the
/// order wgpu reads them (+X, −X, +Y, −Y, +Z, −Z), or `None` for an image
/// that is not one this can read.
///
/// The mapping is three.js's `equirectUv` (`common.glsl.js`): a direction
/// reads the image at `u = atan2(z, x) / 2π + 0.5`, `v = asin(y) / π + 0.5`
/// — and a cube face's texel is the direction the GL cubemap convention
/// gives it, the same one Bevy samples by. Each texel takes the nearest
/// image texel: at a face of 256 from a 1k or 2k sky the step is two to
/// four texels, and a box filter at that step would smear the sun.
///
/// What this does NOT do is three.js's PMREM: that prefilters the cube per
/// roughness with the GGX lobe, where the mip chain here is a box filter.
/// The reflected sky reads the same; a rough surface's blur is a different
/// shape — the recorded gap of every environment board.
pub fn equirect_to_room(image: &Image) -> Option<EquirectRoom> {
    use bevy::render::render_resource::TextureFormat;
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 || w != h * 2 {
        return None;
    }
    let size = EQUIRECT_FACE.min(w / 4).max(1);
    match image.texture_descriptor.format {
        TextureFormat::Rgba8UnormSrgb | TextureFormat::Rgba8Unorm => {
            let data = image.data.as_ref()?;
            let sample = |col: usize, row: usize| -> [u8; 3] {
                let at = (row.min(h as usize - 1) * w as usize + col.min(w as usize - 1)) * 4;
                [data[at], data[at + 1], data[at + 2]]
            };
            let mut faces: [Vec<[u8; 3]>; 6] =
                std::array::from_fn(|_| vec![[0; 3]; (size * size) as usize]);
            for (face, pixels) in faces.iter_mut().enumerate() {
                for row in 0..size {
                    for col in 0..size {
                        let (uc, vr) = uv_to_texel(face_direction(face, col, row, size), w, h);
                        pixels[(row * size + col) as usize] = sample(uc, vr);
                    }
                }
            }
            Some(EquirectRoom::EightBit(Room { face: size, faces }))
        }
        TextureFormat::Rgba32Float => {
            let data = image.data.as_deref()?;
            let (floats, _rest) = data.as_chunks::<4>();
            let floats: Vec<f32> = floats.iter().map(|b| f32::from_le_bytes(*b)).collect();
            let sample = |col: usize, row: usize| -> [f32; 3] {
                let at = (row.min(h as usize - 1) * w as usize + col.min(w as usize - 1)) * 4;
                [floats[at], floats[at + 1], floats[at + 2]]
            };
            let mut faces: [Vec<[f32; 3]>; 6] =
                std::array::from_fn(|_| vec![[0.0; 3]; (size * size) as usize]);
            for (face, pixels) in faces.iter_mut().enumerate() {
                for row in 0..size {
                    for col in 0..size {
                        let (uc, vr) = uv_to_texel(face_direction(face, col, row, size), w, h);
                        pixels[(row * size + col) as usize] = sample(uc, vr);
                    }
                }
            }
            Some(EquirectRoom::Float(FloatRoom { face: size, faces }))
        }
        _ => None,
    }
}

/// The world direction of one texel of a cube face, by the GL cubemap
/// convention (s right, t down, both −1..1), which is what wgpu and Bevy read.
///
/// The face order is wgpu's (+X, −X, +Y, −Y, +Z, −Z) and the texel frames
/// are the GL cubemap convention — except that Bevy reads the two Z faces
/// the other way round: measured on a sky whose colours name their
/// directions (round 59), a chrome sphere's centre — the +z it reflects
/// back at the camera — read the −z colour until the two were swapped.
fn face_direction(face: usize, col: u32, row: u32, size: u32) -> [f32; 3] {
    let s = 2.0 * (col as f32 + 0.5) / size as f32 - 1.0;
    let t = 2.0 * (row as f32 + 0.5) / size as f32 - 1.0;
    let d = match face {
        0 => [1.0, -t, -s], // +X
        1 => [-1.0, -t, s], // −X
        2 => [s, 1.0, t],   // +Y
        3 => [s, -1.0, -t], // −Y
        4 => [s, -t, -1.0], // the face Bevy reads for +Z holds −z
        _ => [-s, -t, 1.0], // and the one it reads for −Z holds +z
    };
    let len = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    d.map(|v| v / len)
}

/// Where a direction reads a 2:1 image: three.js's `equirectUv`, with the row
/// counted from the top (a loaded image's first row is its top; three.js's
/// flipY texture reads v = 1 there too).
fn uv_to_texel(dir: [f32; 3], w: u32, h: u32) -> (usize, usize) {
    const TAU: f32 = std::f32::consts::TAU;
    const PI: f32 = std::f32::consts::PI;
    let u = (dir[2].atan2(dir[0]) / TAU + 0.5).rem_euclid(1.0);
    let v = dir[1].clamp(-1.0, 1.0).asin() / PI + 0.5;
    let col = (u * w as f32) as usize;
    let row = ((1.0 - v) * h as f32) as usize;
    (col, row)
}

/// A float room: six square faces of linear RGB, for an .hdr sky.
///
/// The float twin of [`Room`]: the same face order, the same mip chain (each
/// level the 2x2 average of the one above, in linear light), built as an
/// `Rgba32Float` cube. A float room keeps the sky's highlights — the sun at
/// 50, a lamp at 12 — that an 8-bit room would clip to white.
#[derive(Debug, Clone, PartialEq)]
pub struct FloatRoom {
    /// Face width (and height) at mip 0.
    pub face: u32,
    /// The six faces at mip 0, linear RGB, in the order +X, −X, +Y, −Y, +Z, −Z.
    pub faces: [Vec<[f32; 3]>; 6],
}

impl FloatRoom {
    /// The cube with its complete mip chain, as an `Rgba32Float` image.
    pub fn build(&self) -> Image {
        let size = self.face;
        let levels = mip_levels(size);
        let mut data: Vec<u8> = Vec::new();
        for face in &self.faces {
            let mut level = face.clone();
            let mut width = size as usize;
            for _ in 0..=levels {
                for pixel in level.iter().take(width * width) {
                    for v in pixel {
                        data.extend_from_slice(&v.to_le_bytes());
                    }
                    data.extend_from_slice(&1.0f32.to_le_bytes());
                }
                level = halve_f32(&level, width);
                width = (width / 2).max(1);
            }
        }
        let mut image = Image::new_uninit(
            bevy::render::render_resource::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 6,
            },
            bevy::render::render_resource::TextureDimension::D2,
            bevy::render::render_resource::TextureFormat::Rgba32Float,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.data = Some(data);
        image.texture_descriptor.mip_level_count = levels + 1;
        image.texture_view_descriptor =
            Some(bevy::render::render_resource::TextureViewDescriptor {
                dimension: Some(bevy::render::render_resource::TextureViewDimension::Cube),
                ..Default::default()
            });
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            address_mode_w: ImageAddressMode::ClampToEdge,
            ..Default::default()
        });
        image
    }
}

/// One mip level down in float: each texel the average of the 2x2 block above.
fn halve_f32(level: &[[f32; 3]], width: usize) -> Vec<[f32; 3]> {
    let half = (width / 2).max(1);
    let mut out = vec![[0.0f32; 3]; half * half];
    for y in 0..half {
        for x in 0..half {
            let mut sum = [0.0f32; 3];
            let mut count = 0.0f32;
            for dy in 0..2 {
                for dx in 0..2 {
                    let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                    if sx < width && sy < width {
                        let at = sy * width + sx;
                        for c in 0..3 {
                            sum[c] += level[at][c];
                        }
                        count += 1.0;
                    }
                }
            }
            for c in 0..3 {
                out[y * half + x][c] = sum[c] / count;
            }
        }
    }
    out
}

/// One environment, as whichever of Bevy's two environment components is
/// honest for its source.
///
/// A **sky** — a raw cubemap resampled from an equirectangular image or
/// stitched from six faces — goes through
/// [`bevy::light::GeneratedEnvironmentMapLight`], which filters on the GPU: a
/// Lambertian convolution into a 32x32 irradiance cube, and a GGX convolution
/// per mip level for the specular one. That is the pipeline three.js's PMREM
/// is, one source cube in and both maps out. Handing a raw sky to
/// [`bevy::light::EnvironmentMapLight`]'s two fields instead — what this
/// plugin used to do — gives the diffuse term a *sharp* map where it needs an
/// integral, and a box-filtered chain where the specular term needs a GGX lobe;
/// measured on the light-probe example (round 62), a white roughness-0 sphere
/// lit by the pisa sky read 102 against three.js's 164, with the sky mirrored
/// where three.js has a diffuse ball.
///
/// The **studio preset** is the other case, and the reason this is two shapes
/// and not one: [`Room`] is a *drawn* room, built by hand as bands of colour
/// (a ceiling, walls, a floor, panels) so that its mip chain already reads as a
/// smooth ladder. It is an approximation of filtered light, not a photograph of
/// an unfiltered one — running it through the generator a second time filters
/// an already-filtered sky, and the corridor board measured exactly that
/// (gunmetal faces 7 to 13 levels dark). So the studio keeps
/// `EnvironmentMapLight`, with the room's own chain standing in for both maps,
/// which is what it was drawn for.
fn environment_light(
    source: Handle<Image>,
    intensity: f32,
    source_is_a_sky: bool,
) -> EnvironmentLight {
    if source_is_a_sky {
        EnvironmentLight::Generated(bevy::light::GeneratedEnvironmentMapLight {
            environment_map: source,
            intensity,
            rotation: bevy::math::Quat::IDENTITY,
            affects_lightmapped_mesh_diffuse: true,
        })
    } else {
        EnvironmentLight::PreFiltered(bevy::light::EnvironmentMapLight {
            diffuse_map: source.clone(),
            specular_map: source,
            intensity,
            ..Default::default()
        })
    }
}

/// Which component a scene environment becomes; see [`environment_light`].
#[derive(Clone)]
pub enum EnvironmentLight {
    /// A raw sky, filtered once by the renderer.
    Generated(bevy::light::GeneratedEnvironmentMapLight),
    /// An image already drawn as a filtered room (the studio preset).
    PreFiltered(bevy::light::EnvironmentMapLight),
}

impl EnvironmentLight {
    /// The brightness the document asked for.
    pub fn intensity(&self) -> f32 {
        match self {
            Self::Generated(light) => light.intensity,
            Self::PreFiltered(light) => light.intensity,
        }
    }

    /// The image behind it.
    pub fn source(&self) -> &Handle<Image> {
        match self {
            Self::Generated(light) => &light.environment_map,
            Self::PreFiltered(light) => &light.diffuse_map,
        }
    }
}

/// The studio room for `preset`, or `None` for a preset that does not exist.
fn studio(preset: &str) -> Option<Room> {
    match preset {
        "studio" => Some(Room::new(STUDIO_FACE)),
        _ => None,
    }
}

/// Every environment this plugin has generated, by preset name.
#[derive(Resource, Default)]
pub struct EnvironmentImages(HashMap<String, Handle<Image>>);

impl EnvironmentImages {
    /// The cubemap generated for `preset`, when one was.
    pub fn get(&self, preset: &str) -> Option<&Handle<Image>> {
        self.0.get(preset)
    }

    /// Says `handle` is the cubemap for `preset`.
    pub fn insert(&mut self, preset: String, handle: Handle<Image>) {
        self.0.insert(preset, handle);
    }
}

// ---- the generated room ---------------------------------------------------

/// A room, as six square faces of pixels.
///
/// The faces are in the order a wgpu cubemap wants them — +X, −X, +Y, −Y, +Z,
/// −Z — which is also the order their colours are decided in. Each face is
/// rows of RGB triples, top row first, and the faces are square and n×n.
#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    /// Face width (and height) at mip 0.
    pub face: u32,
    /// The six faces at mip 0, in the order +X, −X, +Y, −Y, +Z, −Z.
    pub faces: [Vec<[u8; 3]>; 6],
}

/// The room's ceiling: the brightest large surface in it.
pub const STUDIO_CEILING: [u8; 3] = [242, 242, 244];
/// The room's walls: pale, and darker than the ceiling.
pub const STUDIO_WALL: [u8; 3] = [186, 186, 190];
/// The room's floor: darker than the walls, so a reflected horizon exists.
pub const STUDIO_FLOOR: [u8; 3] = [52, 52, 56];
/// The light panels on the walls: brighter than the ceiling itself.
pub const STUDIO_PANEL: [u8; 3] = [255, 252, 244];

impl Room {
    /// The studio room with faces `face` texels wide.
    ///
    /// Where each face looks at a cube map's face means, in the coordinates
    /// this uses (u right, v down, the face's own frame as wgpu reads it):
    ///
    /// - ±X and ±Z are walls: each has the ceiling's colour along its top
    ///   quarter and the floor's along its bottom quarter, with the wall's own
    ///   colour between, so that a surface reflecting the horizon reflects a
    ///   sky and a floor that meet;
    /// - +Y is the ceiling, with one panel in the middle of it;
    /// - −Y is the floor;
    /// - −Z — the wall a default camera looks at — carries one panel, which is
    ///   what a metal object in front of the camera has to reflect. The other
    ///   three walls (±X, +Z) carry none.
    pub fn new(face: u32) -> Self {
        let face = face.max(1);
        let size = face as usize;
        let mut faces = std::array::from_fn(|_| vec![[0u8; 3]; size * size]);
        for (index, pixels) in faces.iter_mut().enumerate() {
            for row in 0..size {
                for column in 0..size {
                    pixels[row * size + column] = texel(index, column, row, size);
                }
            }
        }
        Self { face, faces }
    }

    /// The six faces as an image: a cube, sRGB, with the complete mip chain.
    pub fn build(&self) -> Image {
        let size = self.face;
        let levels = mip_levels(size);
        let mut chains: Vec<Vec<Vec<[u8; 3]>>> = Vec::with_capacity(6);
        for face in &self.faces {
            let mut chain = Vec::with_capacity(levels as usize + 1);
            let mut level = face.clone();
            let mut width = size as usize;
            chain.push(level.clone());
            for _ in 0..levels {
                level = halve(&level, width);
                width = (width / 2).max(1);
                chain.push(level.clone());
            }
            chains.push(chain);
        }
        let mut image = self.as_image(&chains);
        image.texture_descriptor.mip_level_count = levels + 1;
        image
    }

    /// The average colour of the whole room at mip 0 — what the picture would
    /// settle to if it were blurred to one texel.
    pub fn mean(&self) -> [f32; 3] {
        let mut sum = [0.0f32; 3];
        let mut count = 0.0f32;
        for face in &self.faces {
            for pixel in face {
                for (channel, value) in sum.iter_mut().zip(pixel) {
                    *channel += f32::from(*value);
                }
                count += 1.0;
            }
        }
        sum.map(|channel| channel / count)
    }

    /// The average colour of one face at mip 0.
    pub fn face_mean(&self, face: usize) -> [f32; 3] {
        let pixels = &self.faces[face];
        let mut sum = [0.0f32; 3];
        for pixel in pixels {
            for (channel, value) in sum.iter_mut().zip(pixel) {
                *channel += f32::from(*value);
            }
        }
        let count = pixels.len() as f32;
        sum.map(|channel| channel / count)
    }
}

impl Room {
    /// The six faces, every level, as one image.
    ///
    /// Layer-major, as `TextureDataOrder::default()` reads it: each face's
    /// whole chain, then the next face's. The descriptor still says one level
    /// when this returns — see [`Room::build`], which is what finishes it.
    fn as_image(&self, chains: &[Vec<Vec<[u8; 3]>>]) -> Image {
        let size = self.face;
        let mut data = Vec::with_capacity(self.levels_bytes());
        for chain in chains {
            let mut width = size as usize;
            for level in chain {
                push_rgba(&mut data, level, width);
                width = (width / 2).max(1);
            }
        }
        // `Image::new` asserts the buffer is exactly one level long, and a mip
        // chain is not: so the image is made uninitialised and filled here.
        // The upload reads the chain out of `mip_level_count` and the buffer
        // (`create_texture_with_data`, `wgpu/src/util/device.rs`), which is why
        // the data goes on last — see [`Room::build`].
        let mut image = Image::new_uninit(
            bevy::render::render_resource::Extent3d {
                width: size,
                height: size,
                depth_or_array_layers: 6,
            },
            bevy::render::render_resource::TextureDimension::D2,
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb,
            RenderAssetUsages::RENDER_WORLD,
        );
        image.data = Some(data);
        image.texture_view_descriptor =
            Some(bevy::render::render_resource::TextureViewDescriptor {
                dimension: Some(bevy::render::render_resource::TextureViewDimension::Cube),
                ..Default::default()
            });
        // The roughness ladder is the mip chain, so the sampler has to be able
        // to walk it: a nearest-mip sampler would step between two roughnesses
        // and nothing in between.
        image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
            mag_filter: ImageFilterMode::Linear,
            min_filter: ImageFilterMode::Linear,
            mipmap_filter: ImageFilterMode::Linear,
            address_mode_u: ImageAddressMode::ClampToEdge,
            address_mode_v: ImageAddressMode::ClampToEdge,
            address_mode_w: ImageAddressMode::ClampToEdge,
            ..Default::default()
        });
        image
    }

    /// How many bytes six faces with every level take.
    pub fn levels_bytes(&self) -> usize {
        let mut width = self.face as usize;
        let mut bytes = 0;
        for _ in 0..=mip_levels(self.face) {
            bytes += width * width * 4 * 6;
            width = (width / 2).max(1);
        }
        bytes
    }
}

/// How many mip levels come after the first, for a face `size` texels wide.
fn mip_levels(size: u32) -> u32 {
    let mut levels = 0;
    let mut width = size;
    while width > 1 {
        width /= 2;
        levels += 1;
    }
    levels
}

/// The colour of one texel of face `face`, at `column`, `row`.
fn texel(face: usize, column: usize, row: usize, size: usize) -> [u8; 3] {
    let top = row * 4 < size;
    let bottom = row * 4 >= size * 3;
    match face {
        // +X, −X, +Z: a wall, between the ceiling and the floor of the room.
        0 | 1 | 4 => {
            if top {
                STUDIO_CEILING
            } else if bottom {
                STUDIO_FLOOR
            } else {
                STUDIO_WALL
            }
        }
        // +Y: the ceiling, with one panel in the middle of it.
        2 => {
            if inset(column, row, size, 30) {
                STUDIO_PANEL
            } else {
                STUDIO_CEILING
            }
        }
        // −Y: the floor.
        3 => STUDIO_FLOOR,
        // −Z, the wall in front: one panel, which is what a metal object
        // standing in front of the camera reflects.
        _ => {
            if top {
                STUDIO_CEILING
            } else if bottom {
                STUDIO_FLOOR
            } else if inset(column, row, size, 33) {
                STUDIO_PANEL
            } else {
                STUDIO_WALL
            }
        }
    }
}

/// Whether `column`, `row` is in the middle `percent` of a `size`-wide square.
fn inset(column: usize, row: usize, size: usize, percent: usize) -> bool {
    let margin = size * (100 - percent) / 200;
    let span = size.saturating_sub(margin * 2);
    column >= margin && column < margin + span && row >= margin && row < margin + span
}

/// Appends one mip level, RGB triples to RGBA bytes, to `out`.
fn push_rgba(out: &mut Vec<u8>, level: &[[u8; 3]], width: usize) {
    out.reserve(level.len() * 4);
    for pixel in level.iter().take(width * width) {
        out.extend_from_slice(pixel);
        out.push(255);
    }
}

/// One mip level down: each texel the average of the 2×2 block above it.
fn halve(level: &[[u8; 3]], width: usize) -> Vec<[u8; 3]> {
    let half = (width / 2).max(1);
    let mut smaller = vec![[0u8; 3]; half * half];
    for row in 0..half {
        for column in 0..half {
            let mut sum = [0u32; 3];
            let mut count = 0u32;
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let y = (row * 2 + dy).min(width - 1);
                let x = (column * 2 + dx).min(width - 1);
                for (channel, value) in sum.iter_mut().zip(level[y * width + x]) {
                    *channel += u32::from(value);
                }
                count += 1;
            }
            smaller[row * half + column] = sum.map(|channel| ((channel + count / 2) / count) as u8);
        }
    }
    smaller
}

#[cfg(test)]
mod tests;
