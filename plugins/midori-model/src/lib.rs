//! Official plugin: world-space glTF models, tinted by the scene.
//!
//! The plugin owns the scene node kind `model.gltf`, declared in its
//! `akivili.plugin.toml` and interpreted straight from the scene document:
//!
//! ```toml
//! [[nodes]]
//! id = "bench"
//! kind = "model.gltf"
//! [nodes.transform]
//! x = 0.0
//! y = 0.0
//! z = 0.0
//! [nodes.config]
//! asset = "cube.glb"
//! color = "#58a6ff"
//! scale = 1.0
//! ```
//!
//! Unlike the interface kinds, a model lives in world space: the engine places
//! it by the node's `[transform]`, and the plugin draws the asset around it.
//!
//! Two choices are worth stating, because they decide what a still can show:
//!
//! - **The asset is drawn flat, in one color from the scene.** A scene is a
//!   document, and the color is part of the document: what is on screen is
//!   what the file says. Lighting and material libraries are a later concern
//!   (they change what the same document looks like on different machines).
//! - **The asset path is resolved against the scene's own directory**, so a
//!   scene and its models travel together. `midori validate` reports a
//!   missing file before a window ever opens.
//!
//! # Surfaces (the family's material roles)
//!
//! A document may say what a model is made of instead of its flat colour:
//! `material = "native"` keeps the file's materials, and `material = "machine"`
//! / `"shell"` / `"holographic"` draw the whole model in one of the roles
//! chest's display board uses (`services/three/shaders.ts` and
//! `composables/holographicBoard.ts` in shittim-chest) — the dark-mode values,
//! measured on the running board:
//!
//! | role          | what it is                                   | measured                                  |
//! |---------------|----------------------------------------------|-------------------------------------------|
//! | `machine`     | solid gunmetal machinery                     | `#4a5a6a`, metallic 0.88, roughness 0.35 |
//! | `shell`       | a translucent housing the machinery shows    | `#3a4a5a`, opacity 0.275, double sided    |
//! | `holographic` | an additive ghost with animated scan lines  | accent rim, core 0.05, edge 0.85          |
//!
//! `accent` tints what each role takes from the theme. **It is read as
//! linear**: the board builds its accent as `Color(r/255, g/255, b/255)`, which
//! three.js takes as already-linear (`holographicBoard.ts:476-493`), so
//! `#4091ff` is the triple (0.251, 0.569, 1.0) and not its sRGB decode.
//! `material` and `color` name two different looks, so writing both is refused.
//!
//! The holographic surface moves: its scan bands, flow pulses and breathing
//! follow [`SceneClock`], so a still at `--at 2` is the picture of second two.
//!
//! # Placement: the wrapper and the rig
//!
//! chest places a model as a wrapper that stands at the fixture, with the
//! parsed rig inside it shifted by the *negative* of that fixture — so a file
//! whose geometry is already baked in world coordinates lands where the file
//! put it, and the wrapper's turn and scale still apply around the fixture.
//! `offset` is that inner shift: the node's `[transform]` is the wrapper, and
//! a point of the model lands at `fixture + rotate · (scale · (point + offset))`.
//! With `offset = −fixture` — a world-space file — that is chest's
//! `rotate · scale · (point − fixture) + fixture` exactly, scale and turn
//! included (`an_offset_is_chests_rig_inside_the_wrapper` holds it).
//!
//! ```toml
//! [[nodes]]
//! id = "stack"
//! kind = "model.gltf"
//! [nodes.transform]
//! x = 28.39
//! y = 1.62
//! z = 23.05
//! [nodes.config]
//! asset = "box1_rsoc_stack.glb"
//! offset = [-28.39, -1.62, -23.05]
//! material = "machine"
//! accent = "#4091ff"
//! ```

#![forbid(unsafe_code)]

mod basic;
mod gltf;
mod holographic;
pub mod sky;

use std::path::{Path, PathBuf};

use bevy::app::App;
use bevy::asset::AssetServer;
use bevy::camera::visibility::Visibility;
use bevy::color::{Color, LinearRgba};
use bevy::ecs::change_detection::Mut;
use bevy::ecs::entity::Entity;
use bevy::ecs::hierarchy::{ChildOf, Children};
use bevy::ecs::prelude::{Added, Changed, Commands, Component, Query, Res, ResMut, Resource, With};
use bevy::ecs::schedule::IntoScheduleConfigs;
use bevy::ecs::system::ParamSet;
use bevy::ecs::system::SystemParam;
use bevy::ecs::world::World;
use bevy::gltf::GltfAssetLabel;
use bevy::mesh::Mesh3d;
use bevy::pbr::MeshMaterial3d;
use bevy::pbr::StandardMaterial;
use bevy::platform::collections::HashMap;
use bevy::shader::Shader;
use bevy::transform::prelude::Transform;
use bevy::world_serialization::WorldAssetRoot;
use midori_plugin::values::ColorSpec;
use midori_plugin::{
    MaterialWish, MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneAssets,
    SceneClock, SceneNode, ScenePlugin, bundled_manifest, parse_config,
};
use serde::Deserialize;

use basic::basic_shader;
pub use basic::{BASIC_SHADER_HANDLE, BasicMaterial};
use holographic::holo_shader;
pub use holographic::{HOLO_SHADER_HANDLE, HolographicMaterial};

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// The configuration of a `model.gltf`. `asset` is the only required key.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
    /// The glTF file, resolved against the scene's directory unless absolute.
    pub asset: String,
    /// The flat color the whole model is drawn in.
    ///
    /// Absent and no `material`: the model is drawn white (the default it has
    /// always had). Written together with `material`: refused — they are two
    /// different looks, and a document names one.
    #[serde(default)]
    pub color: Option<ColorSpec>,
    /// A uniform scale applied to the whole model.
    #[serde(default = "unit_scale")]
    pub scale: f32,
    /// Which scene inside the file to show; the first one when absent.
    #[serde(default)]
    pub scene: Option<usize>,
    /// How the model is turned, in radians about x, y and z.
    ///
    /// The envelope's `[nodes.transform]` places a node and does not turn it; a
    /// model that came out of another tool is usually authored facing whatever
    /// that tool considered forward, so the turn belongs to the model. The slot
    /// keeps carrying the model's own shape — its size and its turn — and never
    /// its place, which stays the node's.
    #[serde(default)]
    pub rotate: [f32; 3],
    /// Keep the file's own materials instead of drawing the model flat.
    ///
    /// A scene's colour is part of the document, and that is right for a scene
    /// written by hand. An asset exported from somewhere else often carries
    /// materials that *are* the content — a proper display board shows what the
    /// exporter made, not a flat colour chosen here — so a document can say so
    /// with `native = true`, and then nothing under the node is tinted.
    #[serde(default)]
    pub native: bool,
    /// Draw the file's materials with the Lambert lobe instead of PBR.
    ///
    /// three.js `MeshLambertMaterial` is `albedo × Σ light × N·L / π` and
    /// nothing else; a PBR renderer draws the same glTF material with
    /// Burley's diffuse lobe plus GGX specular, which is brighter on slanted
    /// faces (measured by the `lambert probe` lane). A document whose content
    /// was authored for Lambert says so here. Needs `native = true`: a flat
    /// colour or a role replaces the file's materials anyway.
    #[serde(default)]
    pub lambert: bool,
    /// Asks for the Phong shading three.js's `MeshPhongMaterial` draws: the
    /// Lambert diffuse this plugin already does, plus a Blinn-Phong highlight.
    ///
    /// Written as `[r, g, b]` and a shininess — `MeshPhongMaterial`'s
    /// `specular` and `shininess`. Both are the document's to name: a glTF file
    /// carries a metallic-roughness pair, and no honest reading of it produces
    /// a Phong pair. Left out means no highlight.
    #[serde(default)]
    pub phong: Option<PhongSpec>,
    /// Cut the file's meshes with a plane — three.js `clippingPlanes` on a
    /// material: a fragment whose `dot(p, normal) + distance` is negative is
    /// never drawn, whatever mode it shades in. three.js's `Plane` is
    /// `normal` and `constant`; the document writes the same two. One plane:
    /// the example this exists for clips with one, and a second would want a
    /// different uniform shape.
    #[serde(default)]
    pub clip: Option<ClipSpec>,
    /// Mirror an environment on the file's materials — three.js `envMap` on
    /// a `MeshBasicMaterial` (`combine: Multiply`, the default): the surface
    /// shows the sky reflected about its normal, times the material's colour.
    /// `true` reflects the scene's environment (needs a `light.environment`);
    /// a table with `mips` — one row of six cube faces per level, each row
    /// half the one above — reflects a hand-made mip chain instead, the way
    /// three.js's `cubeTexture.mipmaps` does (the cubemap-mipmaps example).
    /// `wireframe = true` draws the model's meshes through Bevy's line pass
    /// and nothing else; `wireframe = "overlay"` keeps the shaded surface and
    /// rings every triangle with a black line — three.js's pattern of a
    /// transparent `wireframe: true` mesh sitting on an opaque solid one
    /// (`webgl_geometry_colors` and friends).
    #[serde(default)]
    pub wireframe: Option<WireframeWish>,
    /// The render pass's constant depth bias for this model's meshes (the
    /// same units as `Material::depth_bias`). three.js's wireframe-overlay
    /// examples stack a transparent line mesh on an opaque solid at the SAME
    /// depth; a positive bias lets the overlay win that tie. glTF cannot
    /// carry one, so the scene document names it.
    #[serde(default)]
    pub depth_bias: f32,
    /// `false` marks the model's meshes `NotShadowCaster` (three.js leaves
    /// `castShadow` off unless asked). Left out, meshes cast as bevy does.
    #[serde(default)]
    pub shadow_cast: Option<bool>,
    /// The name of one of the file's own glTF animation clips to play
    /// (three.js's `mixer.clipAction(name)`). Left out, nothing plays.
    #[serde(default)]
    pub animation: Option<String>,
    /// How much the played clip counts, 0..1 (three.js's
    /// `clipAction(name).setEffectiveWeight(w)`). One clip alone at weight 0.5
    /// still plays whole — `play_model_animations` starts exactly one node per
    /// model, so the weight is a share of a mix that has one member; it exists
    /// so a document that cross-fades later does not have to change shape, and
    /// so a weight of zero can hold the pose as three.js's
    /// `setEffectiveWeight(0)` does.
    #[serde(default = "full_weight")]
    pub animation_weight: f64,
    /// Show a `[[cameras]]` entry's image on every mesh of this model, unlit —
    /// the screen that displays what an offscreen camera sees. The name is
    /// the entry's `id`; the image is whatever that camera last drew. A glTF
    /// quad with UVs is the usual carrier; the file's own textures are
    /// replaced, its `color` tints the image.
    #[serde(default)]
    pub image: Option<String>,
    /// A three.js `ShaderPass` to run over `image` instead of showing it
    /// as it is — the post-processing chain. `"dot_screen"` (a halftone
    /// screen) or `"rgb_shift"` (the channels pulled apart); the pass's
    /// parameters come from `post_params`. The mesh shows the PASS's output,
    /// so a chain is a line of screens each reading the one before.
    #[serde(default)]
    pub post: Option<PostPass>,
    /// The parameters for `post`, in the pass's own terms: DotScreen takes
    /// `scale` (dot density) and `angle` (radians, default 1.57); RGBShift
    /// takes `amount` (texture units) and `angle` (radians, default 0).
    #[serde(default)]
    pub post_params: PostParams,
    /// The render layer this screen's meshes live on, 0 or 1 (default 0; a
    /// screen showing the MAIN view is always 1, whatever this says — it must
    /// stay off the main camera). A camera draws a screen only when its
    /// `layers` include this; a composer chain gives each stage its own.
    #[serde(default)]
    pub layer: Option<u32>,
    /// Draw this model's meshes with three.js's `MeshNormalMaterial`: the
    /// world normal as colour, unlit. Its usual job in the examples is a
    /// helper object (a cone marker, a debug shell), which is why it is a
    /// scene option rather than something a glTF file can carry.
    #[serde(default)]
    pub normal_material: bool,
    /// Needs `native = true`.
    #[serde(default)]
    pub envmap: Option<EnvmapSpec>,
    /// Where the pointer stands, in normalized device coordinates (`[-1, 1]`,
    /// y up), and what colour the mesh under it turns — the `mousemove`
    /// highlight three.js's interactive examples do with a raycast.
    ///
    /// Written as `[x, y, r, g, b]`: a bare position turns the mesh three.js's
    /// hover red (`#ff0000`). One pass, at mount: the ray is cast from the
    /// camera through that point, the frontmost mesh under it is redressed in
    /// the same material with `emissive` set, and no other mesh changes. A
    /// pointer that moves at runtime needs the ordinary way of changing a
    /// scene instead.
    #[serde(default)]
    pub hover: Option<[f32; 5]>,
    /// What the model is made of: the file's own materials (`"native"`) or one
    /// of the family's roles. See the module documentation.
    #[serde(default)]
    pub material: Option<Surface>,
    /// The theme colour a role takes its tint and glow from, read as linear.
    #[serde(default)]
    pub accent: Option<ColorSpec>,
    /// Where the parsed rig stands inside the node, before the model's own
    /// scale and turn: the negative of the fixture for a world-space file.
    #[serde(default)]
    pub offset: Option<[f32; 3]>,
    /// How fast the holographic surface moves; 1 is the shipped cadence, 0
    /// freezes it. Other surfaces ignore it.
    #[serde(default = "unit_scale")]
    pub time_scale: f32,
}

/// Asks for a model's own materials to be drawn with the Lambert lobe; see
/// [`ModelConfig::lambert`]. Sits on the node, so every mesh under it is
/// covered by the walk in `dress_new_meshes`.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelLambert;

/// Asks for a model's meshes to be drawn as wireframes; see
/// [`ModelConfig::wireframe`]. Sits on the node, so every mesh under it is
/// covered by the walk in `dress_new_meshes`.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelWireframe(pub WireframeWish);

/// The scene-named depth bias; see [`ModelConfig::depth_bias`]. Sits on the
/// node, covered by the walk in `dress_new_meshes`.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelDepthBias(pub f32);

/// Marks a model's meshes as non-casting for shadow maps (three.js leaves
/// `castShadow` off a mesh by default; glTF cannot say it). Without this a
/// closed room renders its own walls into the lamp's cubemap and shades its
/// whole interior into shadow — measured round 276 on the pointlight
/// shadowmap example, whose room is exactly that box.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelNoShadowCast;

/// Asks the model to PLAY one of its own glTF animation clips (the player
/// bevy_gltf mounts on the animation root). The value is the clip's NAME in
/// the glTF (Idle / Walk / Run). The pose is a function of the scene clock:
/// every frame the player seeks to the clock's seconds, so a still at
/// `--at 1` pins the clip's first second and a profile advances with the
/// scene — the same philosophy the anim.track plugin uses.
#[derive(Component, Debug, Clone)]
pub struct ModelAnimation {
    /// The clip's name in the glTF (Idle / Walk / Run).
    pub clip: String,
    /// How much this clip counts, 0..1.
    pub weight: f64,
    /// The file's asset path: if the Gltf asset was unloaded (bevy's
    /// dependency tracker drops it when the WorldAsset loader drops its
    /// handle), the play system re-issues `load::<Gltf>` from here each
    /// frame until the clips are back.
    pub path: String,
}

/// The animation graph each played clip has been folded into, keyed by the
/// clip handle. bevy 0.20's player starts a node of a graph, not a bare
/// clip, so the first play folds the clip into a graph and the player keeps
/// the graph handle alongside the node index.
#[derive(Debug, Default, Resource)]
struct ModelAnimationGraphs {
    graphs: std::collections::HashMap<
        bevy::asset::Handle<bevy::animation::AnimationClip>,
        (
            bevy::asset::Handle<bevy::animation::graph::AnimationGraph>,
            bevy::animation::graph::AnimationNodeIndex,
        ),
    >,
}

/// Asks for `MeshNormalMaterial` colouring; see `ModelConfig::normal_material`.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelNormalMaterial;

/// The line mesh `wireframe = "overlay"` spawns over a surface. It inherits
/// its node's `ModelWireframe`, so without this marker the next dress pass
/// would see it as a fresh mesh and attach `Wireframe` to the SURFACE as well
/// (Bevy's marker makes a mesh draw only lines), erasing the very surface the
/// overlay exists to ring.
#[derive(Component, Debug, Clone, Copy)]
pub struct WireframeOverlay;
/// What `wireframe` asked for. Untagged so the document can write
/// `wireframe = true` (lines only) or `wireframe = "overlay"` (the shaded
/// surface with a black line on every triangle edge).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum WireframeWish {
    /// `wireframe = true`: the line pass alone.
    Lines(bool),
    /// `wireframe = "overlay"`: the surface, ringed.
    Overlay(Overlay),
}

/// A three.js `ShaderPass`, by the shader the example names. Each is
/// transcribed in `basic.wesl` under the `POST` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostPass {
    /// `DotScreenShader`: a rotated halftone screen.
    DotScreen,
    /// `RGBShiftShader`: the colour channels pulled apart.
    RgbShift,
}

/// What `post_params` reads: both passes' parameters, each using its own
/// two and ignoring the rest.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PostParams {
    /// DotScreen: the dot density (`scale`). RGBShift: the channel offset in
    /// texture units (`amount`).
    pub scale: f32,
    /// Both passes: the screen's / the offset's rotation in radians.
    pub angle: f32,
}
impl Default for PostParams {
    fn default() -> Self {
        // three.js's own defaults: DotScreen `angle` 1.57, scale 1; RGBShift
        // `amount` 0.001, angle 0. One struct serves both, so the angle
        // defaults to the DotScreen's and a document writes its own.
        Self {
            scale: 1.0,
            angle: 1.57,
        }
    }
}

/// The one word `wireframe` accepts besides a boolean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Overlay {
    /// Keeps the shaded surface and rings each triangle with a black line.
    Overlay,
}

impl WireframeWish {
    /// Whether the shaded surface is kept.
    pub fn keeps_the_surface(self) -> bool {
        matches!(self, Self::Overlay(_))
    }
}

/// What `envmap` names: the scene's environment, or a hand-made mip chain.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum EnvmapSpec {
    /// `envmap = true`: the scene's `light.environment` image.
    Scene(bool),
    /// `envmap = { mips = [[six faces], [six faces], ...] }`: one equirect
    /// per level, composed as the chain — three.js's manual cube mipmaps.
    Mips {
        /// One row of six cube faces (+x, -x, +y, -y, +z, -z) per level,
        /// each row half the one above.
        mips: Vec<[String; 6]>,
    },
}

impl Default for EnvmapSpec {
    fn default() -> Self {
        Self::Scene(false)
    }
}

impl EnvmapSpec {
    /// Whether the document asked for a mirror at all.
    pub fn wanted(&self) -> bool {
        match self {
            Self::Scene(on) => *on,
            Self::Mips { .. } => true,
        }
    }
}

/// The nodes that asked for the environment mirror.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct ModelEnvmap(pub EnvmapSpec);

/// What `clip` names: one plane (`normal`, `distance` — three.js
/// `new THREE.Plane(normal, constant)`) or a list of them with three.js
/// `clipIntersection`'s combine rule.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ClipSpec {
    /// A single plane.
    Single {
        /// The plane's unit normal, in the world.
        normal: [f32; 3],
        /// `Plane.constant`: points with `dot(p, normal) + constant < 0` are
        /// cut.
        distance: f32,
    },
    /// Up to four planes, combined by `intersection`.
    Many {
        /// The planes, each `[[nx, ny, nz], constant]`.
        planes: Vec<([f32; 3], f32)>,
        /// three.js `clipIntersection`: `true` cuts only where every plane
        /// cuts; `false` (three.js's default) where any does.
        #[serde(default)]
        intersection: bool,
    },
}

impl ClipSpec {
    /// The planes as flat `[normal, constant]` rows.
    pub fn rows(&self) -> Vec<[f32; 4]> {
        match self {
            Self::Single { normal, distance } => vec![[normal[0], normal[1], normal[2], *distance]],
            Self::Many { planes, .. } => planes
                .iter()
                .map(|([x, y, z], d)| [*x, *y, *z, *d])
                .collect(),
        }
    }

    /// three.js `clipIntersection`.
    pub fn intersection(&self) -> bool {
        match self {
            Self::Single { .. } => false,
            Self::Many { intersection, .. } => *intersection,
        }
    }
}

/// The nodes that asked for a clipping plane.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct ModelClip(pub ClipSpec);

/// The hand-made mip chains composed so far, by the joined list of their files.
#[derive(Resource, Default)]
pub struct EnvmapMipImages(
    std::collections::HashMap<String, bevy::asset::Handle<bevy::image::Image>>,
);

/// The key a `mips` table is kept under.
fn mips_key(mips: &[[String; 6]]) -> String {
    mips.iter()
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join("|")
}

/// [`mips_key`] over any sequence of rows.
fn mips_key_of(rows: &Vec<[String; 6]>) -> String {
    mips_key(rows.as_slice())
}

/// Composes every `envmap = { mips = ... }` whose files are all in: one
/// equirectangular image per level, stacked as the chain — three.js's
/// `cubeTexture.mipmaps = [...]`, where the driver is told not to generate
/// its own and the hand-made chain is what gets sampled. Each row of six
/// faces goes through the same `faces_to_equirect` the skybox uses; the rows
/// must halve, and the image carries `mip_level_count` so nothing regenerates
/// it (the mipmap system touches single-level images only).
fn finish_envmap_mips(
    server: Option<Res<bevy::asset::AssetServer>>,
    nodes: Query<(Entity, &ModelEnvmap), bevy::ecs::query::Without<ModelEnvmapBuilt>>,
    made: ResMut<EnvmapMipImages>,
    mut commands: Commands<'_, '_>,
) {
    let Some(server) = server else {
        return;
    };
    for (entity, wish) in nodes.iter() {
        let EnvmapSpec::Mips { mips } = &wish.0 else {
            commands.entity(entity).insert(ModelEnvmapBuilt);
            continue;
        };
        let key = mips_key_of(mips);
        if !made.0.contains_key(&key) {
            // The files are loaded through the asset server and announced as
            // scene images, so the still waits for them; the chain is
            // composed the frame the last one is in.
            let loaded: Vec<Vec<bevy::asset::Handle<bevy::image::Image>>> = mips
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|file| server.load(file.clone()))
                        .collect::<Vec<_>>()
                })
                .collect();
            for handle in loaded.iter().flatten() {
                commands.spawn(midori_plugin::SceneImage(handle.clone()));
            }
            commands.entity(entity).insert(PendingEnvmapMips {
                key,
                handles: loaded,
            });
            commands.entity(entity).insert(ModelEnvmapBuilt);
        }
    }
}

/// A `mips` table whose files are loading: the key its chain will be kept
/// under, and the handles.
#[derive(Component, Debug, Clone, PartialEq)]
pub struct PendingEnvmapMips {
    /// The key the composed chain is kept under.
    pub key: String,
    /// One row of six handles per level.
    pub handles: Vec<Vec<bevy::asset::Handle<bevy::image::Image>>>,
}

/// Marks a node whose `mips` table has been handed to the loader (once).
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct ModelEnvmapBuilt;

/// Composes the chains whose files have all arrived.
fn compose_envmap_mips(
    server: Option<Res<bevy::asset::AssetServer>>,
    images: Option<ResMut<bevy::asset::Assets<bevy::image::Image>>>,
    pending: Query<(Entity, &PendingEnvmapMips)>,
    mut made: ResMut<EnvmapMipImages>,
    mut commands: Commands<'_, '_>,
) {
    let (Some(server), Some(mut images)) = (server, images) else {
        return;
    };
    for (entity, wait) in pending.iter() {
        let rows = &wait.handles;
        let all_loaded = rows.iter().flatten().all(|handle| {
            matches!(
                server.load_state(handle.id()),
                bevy::asset::LoadState::Loaded
            )
        });
        if !all_loaded {
            let failed = rows.iter().flatten().any(|handle| {
                matches!(
                    server.load_state(handle.id()),
                    bevy::asset::LoadState::Failed(_)
                )
            });
            if failed {
                commands.entity(entity).remove::<PendingEnvmapMips>();
            }
            continue;
        }
        let mut data = Vec::new();
        let mut width = 0;
        let mut height = 0;
        let mut levels = 0;
        let mut ok = true;
        for row in rows {
            let faces: Vec<&bevy::image::Image> =
                row.iter().filter_map(|handle| images.get(handle)).collect();
            let size = faces.first().map(|face| face.width()).unwrap_or(0);
            fn read(face: &bevy::image::Image, size: u32) -> Option<&[u8]> {
                let uniform = face.width() == size
                    && face.height() == size
                    && matches!(
                        face.texture_descriptor.format,
                        bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb
                            | bevy::render::render_resource::TextureFormat::Rgba8Unorm,
                    );
                if uniform { face.data.as_deref() } else { None }
            }
            let refs: Option<Vec<&[u8]>> = faces.iter().map(|face| read(face, size)).collect();
            let Some(refs) = refs else {
                ok = false;
                break;
            };
            let Ok(six) = <&[&[u8]; 6]>::try_from(refs.as_slice()) else {
                ok = false;
                break;
            };
            if levels == 0 {
                width = size * 4;
                height = size * 2;
            } else if size * 4 != (width >> levels).max(1) && size * 4 != width / (1 << levels) {
                bevy::log::warn!(
                    "midori: an envmap mip chain's rows must halve; the chain is not composed"
                );
                ok = false;
                break;
            }
            data.extend_from_slice(&midori_plugin::faces_to_equirect(*six, size as usize));
            levels += 1;
        }
        if !ok || levels == 0 {
            commands.entity(entity).remove::<PendingEnvmapMips>();
            continue;
        }
        let image = midori_plugin::image_with_chain(data, width, height, levels);
        made.0.insert(wait.key.clone(), images.add(image));
        commands.entity(entity).remove::<PendingEnvmapMips>();
    }
}

/// `[r, g, b]` and a shininess, for [`ModelConfig::phong`].
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PhongSpec {
    /// `MeshPhongMaterial.specular`, in linear light like every other colour a
    /// document names for a material. Left out means three.js's default,
    /// `0x111111`.
    #[serde(default = "default_phong_specular")]
    pub specular: [f32; 3],
    /// `MeshPhongMaterial.shininess`. Left out means three.js's default, 30.
    #[serde(default = "default_phong_shininess")]
    pub shininess: f32,
}

/// `MeshPhongMaterial.specular`'s default, as the rgb a document writes.
fn default_phong_specular() -> [f32; 3] {
    let default = BasicMaterial::default_phong_specular();
    [default.red, default.green, default.blue]
}

/// `MeshPhongMaterial.shininess`'s default.
fn default_phong_shininess() -> f32 {
    BasicMaterial::default_phong_shininess()
}

impl PhongSpec {
    /// The colour as a uniform wants it.
    fn as_linear(self) -> LinearRgba {
        LinearRgba::rgb(self.specular[0], self.specular[1], self.specular[2])
    }
}

/// Asks for the Phong mode; see [`ModelConfig::phong`]. Sits on the node.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelPhong(PhongSpec);

/// A pointer to place once the model's meshes exist; see
/// [`ModelConfig::hover`]. Sits on the node.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelHover {
    pointer: [f32; 2],
    emissive: LinearRgba,
}

/// A material role. See the module documentation for what each one draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    /// The glTF file's own materials, lit by whatever light the scene has.
    Native,
    /// Solid machinery: gunmetal with a faint accent glow.
    Machine,
    /// A translucent housing over the machinery.
    Shell,
    /// An additive ghost with animated scan lines.
    Holographic,
}

impl ModelConfig {
    /// Whether this configuration says two looks at once, or asks a role for
    /// something it cannot use. The message names the key.
    fn look_issue(&self) -> Option<&'static str> {
        if let Some(phong) = self.phong {
            if !phong.specular.iter().all(|v| v.is_finite()) || !phong.shininess.is_finite() {
                return Some("`phong`'s specular and shininess must be finite");
            }
            if phong.shininess < 0.0 {
                return Some("`phong`'s shininess cannot be negative");
            }
            if self.lambert {
                return Some("`phong` and `lambert` are the same mode chosen twice; name one");
            }
            if !self.native {
                return Some("`phong` draws the file's own materials, so it needs `native = true`");
            }
        }
        if let Some(hover) = self.hover {
            if !hover.iter().all(|v| v.is_finite()) {
                return Some("`hover` must be five finite numbers: [x, y, r, g, b]");
            }
            if !(-1.0..=1.0).contains(&hover[0]) || !(-1.0..=1.0).contains(&hover[1]) {
                return Some("`hover`'s x and y are normalized device coordinates, in [-1, 1]");
            }
            if self.material.is_some() || self.color.is_some() {
                return Some(
                    "`hover` redresses the file's own materials, so it needs `native = true` and no `color`",
                );
            }
        }
        if self.lambert && !self.native {
            return Some("`lambert` draws the file's own materials, so it needs `native = true`");
        }
        if self.native && self.material.is_some() {
            return Some("`native` and `material` name two looks; write one");
        }
        if self.color.is_some() && self.material.is_some() {
            return Some("`color` and `material` name two looks; write one");
        }
        if self.accent.is_some() && matches!(self.material, None | Some(Surface::Native)) {
            return Some("`accent` tints a material role; `material` names none");
        }
        if self.material != Some(Surface::Holographic) && self.time_scale != 1.0 {
            return Some("`time_scale` moves a `holographic` material and nothing else");
        }
        // `animation_weight` is a share of the mixer (three.js's
        // `setEffectiveWeight`), so 0..1; and it only means something beside
        // an `animation`, the way `time_scale` only means something beside a
        // holographic surface.
        if !(self.animation_weight.is_finite() && (0.0..=1.0).contains(&self.animation_weight)) {
            return Some("`animation_weight` is a share of the mix, from 0 to 1");
        }
        if self.animation.is_none() && self.animation_weight != 1.0 {
            return Some("`animation_weight` weighs an `animation` clip and nothing else");
        }
        if !(self.time_scale.is_finite() && self.time_scale >= 0.0) {
            return Some("`time_scale` must be zero or a positive number");
        }
        if self
            .offset
            .is_some_and(|offset| offset.iter().any(|value| !value.is_finite()))
        {
            return Some("`offset` must be three finite numbers");
        }
        None
    }

    /// The role this configuration dresses the model in: `None` for the
    /// file's own materials and for a model that is not a role.
    fn dressed(&self) -> Option<Dressed> {
        let surface = self.material?;
        let accent = self
            .accent
            .map_or(bevy::color::LinearRgba::BLACK, accent_as_linear);
        Some(match surface {
            Surface::Native => return None,
            Surface::Machine => Dressed::new(Surface::Machine, accent, 0.0),
            Surface::Shell => Dressed::new(Surface::Shell, accent, 0.0),
            Surface::Holographic => Dressed::new(Surface::Holographic, accent, self.time_scale),
        })
    }
}

/// `accent` as the board's shader receives it: the written channels, taken as
/// linear. chest builds the colour as `Color(r/255, g/255, b/255)`, and three.js
/// reads a three-number `Color` as its working (linear) space — so the theme's
/// `64 145 255` is (0.251, 0.569, 1.0) in the shader, never its sRGB decode.
fn accent_as_linear(accent: ColorSpec) -> bevy::color::LinearRgba {
    let srgba = accent.color().to_srgba();
    bevy::color::LinearRgba::new(srgba.red, srgba.green, srgba.blue, 1.0)
}

/// The default scale: the model as it is authored.
fn unit_scale() -> f32 {
    1.0
}

/// A clip at full strength, the default for `animation`.
fn full_weight() -> f64 {
    1.0
}

impl ModelConfig {
    /// The `ModelAnimation` this configuration asks for, when it names a clip.
    ///
    /// Pulled out of the mount so a test can read the mark without standing up
    /// an `AssetServer`: the mount only inserts it when the asset server exists
    /// (`validate` has none), and a mutation that put `1.0` here in place of
    /// the document's weight left every test green.
    pub fn animation_mark(&self, path: String) -> ModelAnimation {
        ModelAnimation {
            clip: self.animation.clone().unwrap_or_default(),
            weight: self.animation_weight,
            path,
        }
    }

    /// The file this configuration names, resolved against `root`.
    pub fn path(&self, root: &Path) -> PathBuf {
        let written = Path::new(&self.asset);
        if written.is_absolute() {
            written.to_path_buf()
        } else {
            root.join(written)
        }
    }

    /// Mounts the node: puts the model under it, dressed as the document says.
    pub fn mount(self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        if let Some(issue) = self.look_issue() {
            return Err(MountError::config(node, issue));
        }
        if !(self.scale.is_finite() && self.scale > 0.0) {
            return Err(MountError::config(
                node,
                "`scale` must be a positive number",
            ));
        }
        let root = ctx
            .world_scope(|world| {
                world
                    .get_resource::<SceneAssets>()
                    .map(|assets| assets.root.clone())
            })
            .unwrap_or_default();
        let path = self.path(&root);
        if !path.is_file() {
            return Err(MountError::config(
                node,
                format!(
                    "`asset` names `{}`, which is not a file{}",
                    path.display(),
                    if root.as_os_str().is_empty() {
                        String::new()
                    } else {
                        format!(" (searched from {})", root.display())
                    }
                ),
            ));
        }
        // Which scene is shown: the document's `scene` when it names one, and
        // otherwise the scene the FILE nominates — which is what glTF's own
        // `scene` field is for. (It used to be a hard-coded 0. A file that
        // nominated an index it does not have then passed this check with the
        // document none the wiser, reached the loader, and the run produced a
        // blank frame and exit 0 — found by the adversarial review.)
        //
        // Both numbers are checked here, while the document is being checked,
        // before a window opens: the loader refuses an out-of-range index too,
        // but only after reading the model and starting a renderer, and it
        // refuses by logging and drawing nothing. Reading the scenes table
        // costs the JSON chunk and nothing else, so a model whose buffers are
        // large is as cheap to check as a small one.
        let scene = match gltf::scenes_in(&path) {
            Ok(Some(table)) => {
                // The file's own nomination has to be one of its scenes,
                // whoever asked for it — a malformed file is refused on its
                // own account.
                if let Some(nominated) = table.default_scene
                    && !table.contains(nominated)
                {
                    return Err(MountError::config(
                        node,
                        format!(
                            "`asset` names `{}`, which nominates scene {nominated} but {}",
                            path.display(),
                            match table.indices() {
                                Some(indices) => {
                                    format!("declares {} scene(s) ({indices:?})", table.scenes)
                                }
                                None => "declares no scenes".to_owned(),
                            }
                        ),
                    ));
                }
                let chosen = self.scene.or(table.default_scene).unwrap_or(0);
                if !table.contains(chosen) {
                    let shape = match table.indices() {
                        Some(indices) => {
                            format!("declares {} scene(s) ({indices:?})", table.scenes)
                        }
                        None => "declares no scenes, so there is nothing to show".to_owned(),
                    };
                    return Err(MountError::config(
                        node,
                        format!("`scene` is {chosen}, but `{}` {shape}", path.display()),
                    ));
                }
                chosen
            }
            Ok(None) => {
                // Too much JSON to count (see `gltf::JSON_LIMIT`), so the
                // index is handed to the loader unchecked. What that means,
                // measured on a real 4.2 MB `.gltf` (a valid cube with a
                // padded `asset.extras`):
                //
                // - `validate` PASSES it ("0 issue(s)") — nothing here flags
                //   it, because there is nothing to flag a shapeless JSON by.
                // - `run` then does one of two things. A model the loader can
                //   still parse RENDERS CORRECTLY: the same cube, exit 0, a
                //   PNG byte-identical to the sub-limit twin's. One the loader
                //   cannot parse (a dangling mesh reference, a missing buffer,
                //   a nominated scene that is not there) is failed in the
                //   capture with the loader's own reason — exit 4, no PNG.
                //
                // So the file that opens a real hole is a large one whose own
                // `scene` nomination is out of range: it skips the check that
                // exists for exactly that (the next entry up in AGENTS) and
                // reaches the window. The older comment said `run` refuses
                // such a file at "its own validate pass"; it does not — this
                // arm is that pass, and it passes.
                self.scene.unwrap_or(0)
            }
            Err(error) => {
                return Err(MountError::config(
                    node,
                    format!("`asset` names `{}`, which {error}", path.display()),
                ));
            }
        };
        // The asset server's root is the scene's own directory, so a relative
        // path is handed over as written; an absolute one is used as it is.
        let named = if Path::new(&self.asset).is_absolute() {
            path.to_string_lossy().into_owned()
        } else {
            self.asset.clone()
        };
        // What the model is — its colour and its size — is a fact about the
        // document, so this runs in every world, including one that cannot
        // load anything. Nothing returns early above it: a test with a
        // sentinel `Transform` on the node then covers every line that could
        // replace it, whether or not a server is present.
        ctx.insert(Visibility::default());
        if self.lambert {
            ctx.insert(ModelLambert);
        }
        if let Some(wish) = self.wireframe {
            ctx.insert(ModelWireframe(wish));
        }
        if self.depth_bias != 0.0 {
            ctx.insert(ModelDepthBias(self.depth_bias));
        }
        if self.shadow_cast == Some(false) {
            ctx.insert(ModelNoShadowCast);
        }
        if self.animation.is_some() {
            // hold the file's Gltf asset or the clips unload: the model mounts
            // through bevy_scene's WorldAsset route, whose Gltf intermediate is
            // dropped when nothing holds it, and with the Gltf go the clips
            // (measured round 283: gltfs=0 while the meshes drew). The handle
            // rides on the node as a SceneGltfSource component — bevy's idiom
            // for keeping an asset alive — and the capture's watch_assets
            // collects it, so a still waits for this load too.
            let source = ctx.world_scope(|world| {
                world
                    .get_resource::<bevy::asset::AssetServer>()
                    .and_then(|server| server.load::<bevy::gltf::Gltf>(named.clone()).into())
            });
            if let Some(source) = source {
                ctx.insert(self.animation_mark(named.clone()));
                ctx.insert(midori_plugin::SceneGltfSource(source));
            }
        }
        if self.normal_material {
            ctx.insert(ModelNormalMaterial);
        }
        if let Some(phong) = self.phong {
            ctx.insert(ModelPhong(phong));
        }
        if let Some(clip) = self.clip.clone() {
            ctx.insert(ModelClip(clip));
        }
        if self.envmap.as_ref().is_some_and(EnvmapSpec::wanted) {
            ctx.insert(ModelEnvmap(self.envmap.clone().unwrap_or_default()));
        }
        if let Some(hover) = self.hover {
            ctx.insert(ModelHover {
                pointer: [hover[0], hover[1]],
                emissive: LinearRgba::new(hover[2], hover[3], hover[4], 1.0),
            });
        }
        let screen = self.image.as_ref().and_then(|id| {
            ctx.world_scope(|world| {
                world
                    .get_resource::<midori_plugin::OffscreenImages>()
                    .and_then(|images| images.0.get(id).cloned())
            })
        });
        if let Some(handle) = screen {
            let of_main = self.image.as_deref() == Some("main");
            ctx.insert(ModelScreen {
                image: handle,
                of_main,
                layer: self.layer.unwrap_or(0),
                post: self.post.map(|pass| (pass, self.post_params)),
            });
        } else if let Some(dressed) = self.dressed() {
            ctx.insert(ModelSurface(dressed));
        } else if !self.native && self.material.is_none() {
            // No role and not native: the flat colour, white when unwritten —
            // the look every such model has always had.
            ctx.insert(ModelTint(self.color.unwrap_or_default().color()));
        }
        let label = GltfAssetLabel::Scene(scene).from_asset(named);
        let handle = ctx.world_scope(|world| {
            // A world with no asset server exists only to check the document
            // (`midori validate`); the file has been checked, and there is
            // nothing to load into.
            world
                .get_resource::<AssetServer>()
                .map(|server| server.load::<bevy::world_serialization::WorldAsset>(label))
        });
        // The model's slot is spawned in **every** world, and only the asset
        // handle inside it is conditional. That is what gives the unit test
        // teeth: the test world and the real world then have the same shape,
        // so the scale — the one thing this child carries — is asserted by a
        // test rather than left to a still. (A still cannot see it: a slot
        // that translated instead of scaled still leaves both colours in
        // `scenes/bench/two.toml`, and a unit test that has no child to look
        // at sees nothing at all. Both were blind here until this branch
        // went away.)
        //
        // The node keeps the transform the dispatcher gave it — the scene's
        // `[transform]` is where the model stands — and the scale goes on the
        // slot that holds the asset, so scaling never moves the model.
        let scale = self.scale;
        let rotation = bevy::math::Quat::from_euler(
            bevy::math::EulerRot::XYZ,
            self.rotate[0],
            self.rotate[1],
            self.rotate[2],
        );
        // An offset of zero is no offset: the asset then sits on the slot
        // directly, the shape every model had before `offset` existed.
        let offset = self
            .offset
            .filter(|offset| *offset != [0.0, 0.0, 0.0])
            .map(bevy::math::Vec3::from_array);
        ctx.with_children(|children| {
            // Marked as the plugin's own slot in every world, handle or not:
            // a refresh changes the size here, and finds the slot by this. It
            // carries a visibility because the rig under it has one, and a
            // visible child over a parent without it is Bevy's B0004.
            let mut slot = children.spawn((
                ModelSlot,
                Transform::from_scale(bevy::math::Vec3::splat(scale)).with_rotation(rotation),
                Visibility::default(),
            ));
            let Some(offset) = offset else {
                if let Some(handle) = handle {
                    slot.insert(WorldAssetRoot(handle));
                }
                return;
            };
            // The rig stands inside the slot's turn and scale, shifted by the
            // offset — chest's wrapper/rig pair, so a file baked in world
            // coordinates lands where the file put it. It is spawned in every
            // world, as the slot is, and only the handle on it is conditional:
            // a test then sees the offset where it lives. It carries a
            // visibility so the meshes under it inherit one down an unbroken
            // chain (Bevy's B0004 warns of a parent without it).
            slot.with_children(|rig| {
                let mut rig = rig.spawn((
                    ModelRig,
                    Transform::from_translation(offset),
                    Visibility::default(),
                ));
                if let Some(handle) = handle {
                    rig.insert(WorldAssetRoot(handle));
                }
            });
        });
        Ok(())
    }
}

impl ModelConfig {
    /// Changes the model where it stands. Which model it is cannot change in
    /// place — the asset, or which scene of it — so that is mounted again.
    /// The look, the size and the rig's offset can.
    pub fn refresh(
        self,
        was: &SceneNode,
        node: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        if let Some(issue) = self.look_issue() {
            return Err(MountError::config(node, issue));
        }
        if !(self.scale.is_finite() && self.scale > 0.0) {
            return Err(MountError::config(
                node,
                "`scale` must be a positive number",
            ));
        }
        let before: Self = parse_config(was)?;
        // Dressing a model throws the file's own materials away — a role
        // and a flat tint both replace them — so going native again has to
        // read the file afresh. Every other look can be put on where the
        // model stands, meshes and all. An offset that arrives or leaves
        // moves the asset onto or off a rig: a mount too.
        let to_native = self.material == Some(Surface::Native);
        let was_native = before.material == Some(Surface::Native)
            || (before.material.is_none() && before.native);
        if before.asset != self.asset
            || before.scene != self.scene
            || before.offset != self.offset
            || (to_native && !was_native)
        {
            return Ok(Refreshed::NeedsMount);
        }
        let dressed = self.dressed();
        let flat = (dressed.is_none() && !self.native && self.material.is_none())
            .then(|| self.color.unwrap_or_default().color());
        let scale = self.scale;
        let offset = self
            .offset
            .filter(|offset| *offset != [0.0, 0.0, 0.0])
            .map(bevy::math::Vec3::from_array);
        let node_entity = ctx.entity();
        // The look is replaced whole: a tint and a role never both stay, and
        // a native model has neither.
        ctx.remove::<(ModelTint, ModelSurface)>();
        if let Some(dressed) = dressed {
            ctx.insert(ModelSurface(dressed));
        } else if let Some(color) = flat {
            ctx.insert(ModelTint(color));
        }
        ctx.world_scope(|world| {
            // The slot that holds the asset is this plugin's own child of
            // the node, the one with the asset's root on it. Its transform is
            // the size and nothing else, as it was at the mount.
            let slots: Vec<Entity> = world
                .get_entity(node_entity)
                .ok()
                .and_then(|node| node.get::<Children>())
                .map(|children| children.iter().collect::<Vec<_>>())
                .unwrap_or_default()
                .into_iter()
                .filter(|child| world.get::<ModelSlot>(**child).is_some())
                .copied()
                .collect();
            for slot in slots {
                if let Ok(mut slot) = world.get_entity_mut(slot) {
                    slot.insert(
                        Transform::from_scale(bevy::math::Vec3::splat(scale)).with_rotation(
                            bevy::math::Quat::from_euler(
                                bevy::math::EulerRot::XYZ,
                                self.rotate[0],
                                self.rotate[1],
                                self.rotate[2],
                            ),
                        ),
                    );
                }
                // The offset did not change (it is a mount when it does), so
                // the rig is where the mount put it: on the slot, or holding
                // the asset when the offset is not zero.
                if let Some(offset) = offset {
                    for rig in rigs_under(world, slot) {
                        if let Ok(mut rig) = world.get_entity_mut(rig) {
                            rig.insert(Transform::from_translation(offset));
                        }
                    }
                }
            }
            if let Some(color) = flat {
                retint(world, node_entity, color);
            } else if let Some(dressed) = dressed {
                dress(world, node_entity, dressed);
            }
        });
        Ok(Refreshed::Applied)
    }
}

/// The rigs under `slot`: this plugin's own child that holds the asset when
/// the model has an offset.
fn rigs_under(world: &World, slot: Entity) -> Vec<Entity> {
    world
        .get::<Children>(slot)
        .map(|children| {
            children
                .iter()
                .filter(|child| world.get::<ModelRig>(**child).is_some())
                .copied()
                .collect()
        })
        .unwrap_or_default()
}

/// A material role on a model node, with what the role is drawn with. The
/// systems that dress the model's meshes read it off the nearest ancestor.
#[derive(Component, Debug, Clone, Copy, PartialEq)]
pub struct ModelSurface(pub Dressed);

impl ModelSurface {
    /// The role and its parameters.
    pub fn dressed(&self) -> Dressed {
        self.0
    }
}

/// A role with the parameters its material is made from: the accent (linear)
/// and, for the holographic ghost, how fast it moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Dressed {
    /// Which role.
    pub surface: Surface,
    accent: LinearRgba,
    time_scale: f32,
}

impl Dressed {
    /// A role with its accent and clock rate.
    pub fn new(surface: Surface, accent: LinearRgba, time_scale: f32) -> Self {
        Self {
            surface,
            accent,
            time_scale,
        }
    }

    /// The accent, in linear light: the written channels, not their sRGB decode.
    pub fn accent(&self) -> LinearRgba {
        self.accent
    }

    /// How fast the holographic surface moves; 0 for the solid roles.
    pub fn time_scale(&self) -> f32 {
        self.time_scale
    }

    /// What two dressed roles are keyed by: every number by its bits, so the
    /// same role and the same accent share one material and nothing else does.
    fn key(&self) -> DressedKey {
        let accent = self.accent;
        // The clock rate is part of what a ghost is and of nothing else.
        let rate = if self.surface == Surface::Holographic {
            self.time_scale
        } else {
            0.0
        };
        DressedKey(
            self.surface,
            [
                accent.red.to_bits(),
                accent.green.to_bits(),
                accent.blue.to_bits(),
                accent.alpha.to_bits(),
            ],
            rate.to_bits(),
        )
    }
}

/// The map key of a [`Dressed`]: floats keyed by their bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DressedKey(Surface, [u32; 4], u32);

/// The color a model and everything under it is drawn in.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelTint(pub Color);

/// The offscreen image a model's meshes show — `image = "<id>"` on the node;
/// every mesh under it is dressed unlit with this as its texture. Sits on the
/// node like [`ModelTint`], so a mesh that arrives later inherits it.
#[derive(Debug, Component, Clone)]
pub struct ModelScreen {
    /// The offscreen image the meshes show.
    pub image: bevy::asset::Handle<bevy::image::Image>,
    /// Whether the image is the MAIN camera's view (`image = "main"`). Such a
    /// screen must live on a render layer the main camera does not draw, or
    /// it shows the view it is being drawn into; a screen showing an
    /// offscreen camera's view is seen by everyone, the main camera included.
    pub of_main: bool,
    /// The document's render layer for this screen (`layer`), 0 by default.
    pub layer: u32,
    /// The pass over the image, when the document names one; `None` shows the
    /// image as it is.
    pub post: Option<(PostPass, PostParams)>,
}

/// Marks the entity under a model node that holds the model's size — the
/// plugin's own child of the node.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelSlot;

/// Marks the entity under a slot that holds the asset when the model has an
/// offset: the rig, standing inside the slot's turn and scale.
#[derive(Component, Debug, Clone, Copy)]
pub struct ModelRig;

/// The materials the models are drawn with, made once and shared: one flat
/// material per colour, and one per role and accent.
#[derive(Resource, Default)]
pub struct ModelMaterials {
    /// The flat colours.
    flat: HashMap<[u32; 4], bevy::asset::Handle<StandardMaterial>>,
    /// The solid roles: machinery and shells.
    solid: HashMap<DressedKey, bevy::asset::Handle<StandardMaterial>>,
    /// The holographic ghosts, each with its own clock rate.
    ghost: HashMap<DressedKey, bevy::asset::Handle<HolographicMaterial>>,
    /// Whether the basic shortcut has been taken at least once, so its log
    /// line is written once per run rather than once per mesh.
    basic_taken: bool,
}

impl ModelMaterials {
    /// The flat material for `color`, made on first use and kept afterwards.
    fn flat(
        &mut self,
        color: Color,
        library: &mut bevy::asset::Assets<StandardMaterial>,
    ) -> bevy::asset::Handle<StandardMaterial> {
        // Floats are keyed by their bits: two colors are the same material
        // exactly when they print the same.
        let srgba = color.to_srgba();
        let key = [
            srgba.red.to_bits(),
            srgba.green.to_bits(),
            srgba.blue.to_bits(),
            srgba.alpha.to_bits(),
        ];
        if let Some(handle) = self.flat.get(&key) {
            return handle.clone();
        }
        // Flat on purpose: the scene says what color it is, and a still then
        // shows what the document says rather than how a light happened to
        // fall.
        //
        // Alpha below one only shows when the material blends: Bevy's default
        // is opaque and ignores the channel. An animation's `.material.opacity`
        // track (three.js) reaches a tint's alpha through `MaterialWish`, so a
        // fade needs the blend mode — set exactly when the colour is not
        // opaque, so every opaque tint keeps its cheaper material.
        let alpha_mode = if srgba.alpha < 1.0 {
            bevy::material::AlphaMode::Blend
        } else {
            bevy::material::AlphaMode::Opaque
        };
        let handle = library.add(StandardMaterial {
            base_color: color,
            unlit: true,
            alpha_mode,
            ..Default::default()
        });
        self.flat.insert(key, handle.clone());
        handle
    }

    /// The lit material for a solid role, made on first use; `None` when the
    /// role is not a solid one. The values are the board's dark-mode presets,
    /// read off the running scene on every model it dresses this way
    /// (`shaders.ts`: MACHINERY_DARK, SHELL_DARK).
    fn solid(
        &mut self,
        dressed: Dressed,
        library: &mut bevy::asset::Assets<StandardMaterial>,
    ) -> Option<bevy::asset::Handle<StandardMaterial>> {
        let key = dressed.key();
        if let Some(handle) = self.solid.get(&key) {
            return Some(handle.clone());
        }
        let material = match dressed.surface {
            Surface::Machine => StandardMaterial {
                base_color: Color::srgb(
                    0x4a as f32 / 255.0,
                    0x5a as f32 / 255.0,
                    0x6a as f32 / 255.0,
                ),
                metallic: 0.88,
                perceptual_roughness: 0.35,
                clearcoat: 0.5,
                clearcoat_perceptual_roughness: 0.3,
                // `accent * 0.04` in the board's shader, accent taken as linear.
                emissive: dressed.accent() * 0.04,
                ..Default::default()
            },
            Surface::Shell => StandardMaterial {
                base_color: Color::srgba(
                    0x3a as f32 / 255.0,
                    0x4a as f32 / 255.0,
                    0x5a as f32 / 255.0,
                    0.275,
                ),
                metallic: 0.3,
                perceptual_roughness: 0.35,
                clearcoat: 0.2,
                clearcoat_perceptual_roughness: 0.25,
                // Normal alpha blending, both faces drawn, no depth write —
                // the board's `depthWrite: false, side: DoubleSide`.
                alpha_mode: bevy::material::AlphaMode::Blend,
                double_sided: true,
                ..Default::default()
            },
            // Not a solid role: the ghost has its own material, and the
            // file's own materials are never made here.
            Surface::Native | Surface::Holographic => return None,
        };
        let handle = library.add(material);
        self.solid.insert(key, handle.clone());
        Some(handle)
    }

    /// The holographic material for a role and rate, made on first use.
    fn ghost(
        &mut self,
        dressed: Dressed,
        library: &mut bevy::asset::Assets<HolographicMaterial>,
    ) -> bevy::asset::Handle<HolographicMaterial> {
        let key = dressed.key();
        if let Some(handle) = self.ghost.get(&key) {
            return handle.clone();
        }
        let handle = library.add(HolographicMaterial::new(dressed));
        self.ghost.insert(key, handle.clone());
        handle
    }
}

/// The plugin: `model.gltf`.
pub struct ModelPlugin {
    manifest: PluginManifest,
}

impl Default for ModelPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for ModelPlugin {
    /// The glTF file the node names, so a pack can carry it.
    fn files(&self, node: &SceneNode) -> Vec<(String, String)> {
        match parse_config::<ModelConfig>(node) {
            Ok(config) if node.kind == "model.gltf" => vec![("asset".to_owned(), config.asset)],
            _ => Vec::new(),
        }
    }
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            "model.gltf" => parse_config::<ModelConfig>(node)?.mount(node, ctx),
            other => Err(MountError::config(
                node,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn refresh(
        &self,
        was: &SceneNode,
        now: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        match now.kind.as_str() {
            "model.gltf" => parse_config::<ModelConfig>(now)?.refresh(was, now, ctx),
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn build(&self, app: &mut App) {
        // In `PostUpdate`, before the frame is extracted for rendering: the
        // glTF spawner creates a model's meshes during the frame the model is
        // mounted, and a tint applied in `Update` would only reach them in
        // the frame after — measured on the real binary, an added model was
        // drawn grey for one frame and in its colour from the next.
        app.init_resource::<ModelMaterials>()
            .add_systems(bevy::app::PreUpdate, give_images_their_mipmaps)
            .init_resource::<EnvmapMipImages>()
            .add_systems(bevy::app::PostUpdate, finish_envmap_mips)
            .add_systems(
                bevy::app::PostUpdate,
                compose_envmap_mips.after(finish_envmap_mips),
            )
            .add_systems(
                bevy::app::PostUpdate,
                dress_new_meshes.after(compose_envmap_mips),
            )
            .add_systems(bevy::app::PostUpdate, redress_changed)
            .add_systems(bevy::app::PostUpdate, aim_embedded_directionals)
            .add_systems(bevy::app::PostUpdate, advance_ghosts)
            .add_systems(bevy::app::PostUpdate, hover::place_the_pointer)
            .init_resource::<bevy::asset::Assets<bevy::animation::graph::AnimationGraph>>()
            .init_resource::<ModelAnimationGraphs>()
            .add_systems(bevy::app::PostUpdate, play_model_animations);
        // The ghost's material and shader need Bevy's asset server. An
        // application built without it — the bare app the serving tests run,
        // which loads nothing — has no material to make, and `MaterialPlugin`
        // would ask the server for one.
        if !app.world().contains_resource::<AssetServer>() {
            return;
        }
        let mut shaders = app
            .world_mut()
            .resource_mut::<bevy::asset::Assets<Shader>>();
        if shaders.get(&HOLO_SHADER_HANDLE).is_none() {
            // A UUID id is never refused, so the result carries nothing to act on.
            let _ = shaders.insert(
                bevy::asset::AssetId::from(&HOLO_SHADER_HANDLE),
                holo_shader(),
            );
        }
        if shaders.get(&BASIC_SHADER_HANDLE).is_none() {
            let _ = shaders.insert(
                bevy::asset::AssetId::from(&BASIC_SHADER_HANDLE),
                basic_shader(),
            );
        }
        app.add_plugins(bevy::pbr::MaterialPlugin::<HolographicMaterial>::default());
        app.add_plugins(bevy::pbr::MaterialPlugin::<BasicMaterial>::default());
        app.add_plugins(sky::SkyPlugin);
        // Why there are exactly two material types here, and why Lambert is a
        // mode of `BasicMaterial` rather than a third one.
        //
        // Measured with the `editor` lane's own instrument (`tools/editor.py`,
        // xvfb at 1440x900 — the window is 640x400 because the scene says so,
        // and the panel is drawn by egui):
        //
        //   Holographic + Basic                    editor 450 colours, green
        //   Holographic + Basic + DummyMaterial    editor 9 colours: egui draws
        //                                          nothing, the 3D scene is fine
        //
        // `DummyMaterial` was a bare material no scene ever created, so this is
        // about the *number of registered material types*, not about Lambert.
        // The mechanism is not known: Bevy 0.20.1's registration is additive
        // per type, `MATERIAL_BIND_GROUP_INDEX` is one constant every material
        // shares, `queue_material_meshes` takes no type parameter, and
        // `MaterialBindGroupAllocators` keys by `TypeId`. Ruled out by
        // measurement: the new plugin's position in `build`, the width of its
        // uniform block, whether it asks for a prepass/shadows/OIT, and the
        // `TEXTURE_BINDING_ARRAY` warning `bevy_egui` prints (that one appears
        // with two plugins as well, and egui falls back to a non-bindless
        // layout when it fires).
        //
        // So Lambert lives in `BasicMaterial` as `mode = LAMBERT`. That is not
        // a workaround with a cost: the two modes are the two exact shadings a
        // glTF material here can want, and `basic.wesl` branches on a uniform.
        // Whoever adds a third material type must re-run the `editor` lane.
        //
        // The ghost's shader is compiled into the plugin and registered once:
        // a second registration of the same fixed handle would replace the
        // first for no reason.
    }
}

/// The pointer a document places once: three.js's interactive examples turn
/// the mesh under the pointer red with a raycast, and this is the same thing
/// said as data.
///
/// One pass. The ray comes from the camera through the document's normalized
/// device coordinate, Bevy's mesh ray cast answers which triangle is nearest
/// (the same question `Raycaster.intersectObjects` answers), and only the
/// mesh under the pointer is redressed — in the material it already had, with
/// `emissive` set, which is what three.js's `emissive.setHex(0xff0000)`
/// changes. Nothing else in the scene moves, so a still at a moment shows the
/// same picture twice.
pub(crate) mod hover {
    use bevy::asset::Assets;
    use bevy::camera::{Camera, Camera3d, Projection};
    use bevy::ecs::prelude::*;
    use bevy::ecs::system::SystemParam;
    use bevy::pbr::MeshMaterial3d;
    use bevy::picking::mesh_picking::ray_cast::{
        MeshRayCast, MeshRayCastSettings, RayCastVisibility,
    };
    use bevy::shape::Ray3d;
    use bevy::transform::prelude::GlobalTransform;

    use super::{BasicMaterial, ModelHover};

    /// Everything the pointer looks at. Grouped so the system stays within the
    /// argument budget.
    #[derive(SystemParam)]
    pub(crate) struct HoverWorld<'w, 's> {
        nodes: Query<'w, 's, (Entity, &'static ModelHover)>,
        children: Query<'w, 's, &'static Children>,
        dressed: Query<'w, 's, &'static MeshMaterial3d<BasicMaterial>>,
        meshes: Query<'w, 's, (), With<bevy::mesh::Mesh3d>>,
        cameras: Query<'w, 's, (Entity, &'static Camera, &'static Projection), With<Camera3d>>,
        transforms: Query<'w, 's, &'static GlobalTransform>,
    }

    /// The camera-space ray a normalized device coordinate stands for, the
    /// same construction `Raycaster.setFromCamera` uses: from the origin,
    /// through the point on the plane one unit ahead.
    pub(crate) fn direction_through(pointer: [f32; 2], fov: f32, aspect: f32) -> bevy::math::Vec3 {
        let half = (fov * 0.5).tan();
        bevy::math::Vec3::new(pointer[0] * half * aspect, pointer[1] * half, -1.0)
    }

    /// Turn the mesh under a document's pointer its hover colour, once.
    ///
    /// Retries until the model is dressed, so it does not matter whether this
    /// runs before or after `dress_new_meshes` in the same schedule.
    pub(crate) fn place_the_pointer(
        mut commands: Commands,
        // `MeshRayCast` reads `Assets<Mesh>`, and a bare app (the serving
        // tests, which load nothing) has no such resource — the same shape as
        // `Option<ResMut<Assets<StandardMaterial>>>` above. No meshes, no
        // pointer to place.
        mut cast: Option<MeshRayCast>,
        materials: Option<ResMut<Assets<BasicMaterial>>>,
        scene: HoverWorld,
        mut done: Local<Vec<Entity>>,
    ) {
        let (Some(mut materials), Some(cast)) = (materials, cast.as_mut()) else {
            return;
        };
        for (node, pointer) in &scene.nodes {
            if done.contains(&node) {
                continue;
            }
            let Some((camera_entity, camera, projection)) = scene.cameras.iter().next() else {
                continue;
            };
            let (Projection::Perspective(perspective), Ok(mirror)) =
                (projection, scene.transforms.get(camera_entity))
            else {
                continue;
            };
            let Some(viewport) = camera.logical_viewport_size() else {
                continue;
            };
            let direction = direction_through(
                pointer.pointer,
                perspective.fov,
                viewport.x / viewport.y.max(1.0),
            );
            let ray = Ray3d {
                origin: mirror.translation(),
                direction: mirror.rotation()
                    * bevy::math::Dir3::new(direction).unwrap_or(bevy::math::Dir3::NEG_Z),
            };
            // Only this node's meshes: the document asked for one model's
            // pointer, and another model's cube must never answer it.
            let mut reachable = Vec::new();
            let mut stack = vec![node];
            while let Some(current) = stack.pop() {
                if let Ok(more) = scene.children.get(current) {
                    for child in more.iter() {
                        reachable.push(child);
                        stack.push(child);
                    }
                }
            }
            // A model spawns over several frames. While it has no mesh at all
            // the pointer has not been placed yet — that is "not yet", not
            // "nothing there", and giving up would decide it on frame one.
            if reachable.is_empty() || reachable.iter().all(|e| !scene.meshes.contains(*e)) {
                continue;
            }
            let settings = MeshRayCastSettings {
                // `Any`, not `Visible`: three.js's `intersect()` tests only
                // `object.layers` and never `visible`, so the two agree on
                // this. (`Visible` would also be wrong for a second reason —
                // `InheritedVisibility` is propagated in `PostUpdate`, the
                // same schedule this runs in.)
                visibility: RayCastVisibility::Any,
                filter: &|entity: Entity| reachable.contains(&entity),
                early_exit_test: &|_: Entity| true,
            };
            let hit = cast.cast_ray(ray, &settings).first().map(|(e, _)| *e);
            let Some(mesh) = hit else {
                done.push(node);
                continue;
            };
            let Some(handle) = scene.dressed.get(mesh).ok() else {
                // Dressed on a later frame; try again next frame.
                continue;
            };
            let Some(current) = materials.get(&handle.0).cloned() else {
                continue;
            };
            // three.js's hover keeps the material it is and only sets the
            // emissive — it does not rebuild the shading. Cloning preserves
            // the mode (unlit / Lambert / Phong), the Phong specular and
            // shininess, the texture and the alpha mode; rebuilding as the
            // Lambert mode would silently drop a Phong cube's highlight.
            let mut redress = current;
            redress.set_emissive(pointer.emissive);
            let handle = materials.add(redress);
            commands
                .entity(mesh)
                .remove::<MeshMaterial3d<BasicMaterial>>()
                .insert(MeshMaterial3d(handle));
            done.push(node);
        }
    }
}

/// Every mesh under `root`, however deep.
///
/// A model is a handful of levels deep at most; the bound keeps a broken
/// hierarchy from spinning.
pub(crate) fn meshes_under(world: &World, root: Entity) -> Vec<Entity> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    let mut visited = 0usize;
    while let Some(entity) = stack.pop() {
        visited += 1;
        if visited > 100_000 {
            break;
        }
        if world.get::<Mesh3d>(entity).is_some() {
            found.push(entity);
        }
        if let Some(children) = world.get::<Children>(entity) {
            stack.extend(children.iter());
        }
    }
    found
}

/// Draws every mesh under `root` in `color`, and says how many there were.
///
/// A world with no material library — a document check, an application
/// without Bevy's asset plugins — has nothing to draw them with, and none
/// are drawn; that is not a failure, there are no meshes in it either.
pub(crate) fn retint(world: &mut World, root: Entity, color: Color) -> usize {
    let meshes = meshes_under(world, root);
    if meshes.is_empty() || !world.contains_resource::<bevy::asset::Assets<StandardMaterial>>() {
        return 0;
    }
    let handle = world.resource_scope(|world, mut materials: Mut<ModelMaterials>| {
        let mut library = world.resource_mut::<bevy::asset::Assets<StandardMaterial>>();
        materials.flat(color, &mut library)
    });
    for mesh in &meshes {
        if let Ok(mut mesh) = world.get_entity_mut(*mesh) {
            mesh.insert(MeshMaterial3d(handle.clone()));
        }
    }
    meshes.len()
}

/// Dresses every mesh under `root` in its role, and says how many there were.
///
/// A world without the material library a role needs has nothing to draw it
/// with, and none are drawn — the same rule as [`retint`].
pub(crate) fn dress(world: &mut World, root: Entity, dressed: Dressed) -> usize {
    let meshes = meshes_under(world, root);
    if meshes.is_empty() {
        return 0;
    }
    // The material is made once for the whole model, and the meshes are
    // dressed with clones of it; the borrow of the library ends before any
    // mesh is touched.
    let ghost = (dressed.surface == Surface::Holographic)
        .then(|| {
            world.resource_scope(|world, mut materials: Mut<ModelMaterials>| {
                let mut library =
                    world.get_resource_mut::<bevy::asset::Assets<HolographicMaterial>>()?;
                Some(materials.ghost(dressed, &mut library))
            })
        })
        .flatten();
    let solid = (ghost.is_none())
        .then(|| {
            world.resource_scope(|world, mut materials: Mut<ModelMaterials>| {
                let mut library =
                    world.get_resource_mut::<bevy::asset::Assets<StandardMaterial>>()?;
                materials.solid(dressed, &mut library)
            })
        })
        .flatten();
    if ghost.is_none() && solid.is_none() {
        return 0;
    }
    for mesh in &meshes {
        let Ok(mut mesh) = world.get_entity_mut(*mesh) else {
            continue;
        };
        if let Some(ghost) = &ghost {
            mesh.insert(MeshMaterial3d::<HolographicMaterial>(ghost.clone()));
        } else if let Some(solid) = &solid {
            if dressed.surface == Surface::Shell {
                // A housing never casts a solid shadow: the machinery
                // inside it has to stay lit (the board's own rule).
                mesh.insert(bevy::light::NotShadowCaster);
            } else {
                // A model re-dressed as machinery casts again.
                mesh.remove::<bevy::light::NotShadowCaster>();
            }
            mesh.insert(MeshMaterial3d(solid.clone()));
        }
    }
    meshes.len()
}

/// Re-draws every mesh of a model whose look just changed.
fn redress_changed(world: &mut World) {
    // An animation's material wish (three.js's `.material.color` /
    // `.material.opacity` tracks, written by `anim.track` as `MaterialWish`)
    // folds into the node's tint: the colour into its rgb, the opacity into its
    // alpha. The tint is then what `retint` reads, so the material follows the
    // clock without a second path. A node with no tint yet gets one, so a
    // native GLB mesh can be tinted by a track too.
    let wished: Vec<(Entity, MaterialWish)> = world
        .query_filtered::<(Entity, &MaterialWish), Changed<MaterialWish>>()
        .iter(world)
        .map(|(entity, wish)| (entity, wish.clone()))
        .collect();
    for (root, wish) in wished {
        let Ok(mut entity) = world.get_entity_mut(root) else {
            continue;
        };
        let current = entity
            .get::<ModelTint>()
            .map(|tint| tint.0)
            .unwrap_or(Color::WHITE);
        let mut linear = current.to_linear();
        if let Some(color) = wish.color {
            linear.red = color.red;
            linear.green = color.green;
            linear.blue = color.blue;
        }
        if let Some(opacity) = wish.opacity {
            linear.alpha = opacity;
        }
        entity.insert(ModelTint(Color::LinearRgba(linear)));
    }
    let tinted: Vec<(Entity, Color)> = world
        .query_filtered::<(Entity, &ModelTint), Changed<ModelTint>>()
        .iter(world)
        .map(|(entity, tint)| (entity, tint.0))
        .collect();
    for (root, color) in tinted {
        retint(world, root, color);
    }
    let dressed: Vec<(Entity, Dressed)> = world
        .query_filtered::<(Entity, &ModelSurface), Changed<ModelSurface>>()
        .iter(world)
        .map(|(entity, surface)| (entity, surface.dressed()))
        .collect();
    for (root, dressed) in dressed {
        dress(world, root, dressed);
    }
}

/// What a mesh inherits from the nearest model above it.
enum Inherited {
    Tint(Color),
    Role(Dressed),
    Screen(
        bevy::asset::Handle<bevy::image::Image>,
        Option<(PostPass, PostParams)>,
        bool,
        u32,
    ),
}

/// The look of the model a freshly appeared mesh belongs to: the tint or the
/// role on its nearest ancestor.
///
/// A glTF file may name a material of its own; the scene's look wins, because
/// the scene is what the document decides. A mesh loaded before its model
/// stands in the same world, so the ancestor's look is found by walking up.
#[derive(SystemParam)]
struct Looks<'w, 's> {
    parents: Query<'w, 's, &'static ChildOf>,
    tints: Query<'w, 's, &'static ModelTint>,
    /// Nodes whose meshes show a named offscreen image; see `ModelScreen`.
    screens: Query<'w, 's, &'static ModelScreen>,
    surfaces: Query<'w, 's, &'static ModelSurface>,
    /// Any camera carrying a DistanceFog: `basic.wesl` applies no fog, so
    /// while one exists no mesh may take that shortcut.
    fogged_cameras: Query<'w, 's, (), With<bevy::pbr::DistanceFog>>,
    /// Any mesh carrying a Lightmap: the PBR shader samples it after the
    /// unlit gate, driven by the mesh rather than the material, so while one
    /// exists no mesh may take that shortcut.
    lightmapped_meshes: Query<'w, 's, (), With<bevy::pbr::Lightmap>>,
}

impl Looks<'_, '_> {
    fn inherited(&self, entity: Entity) -> Option<Inherited> {
        let mut walker = entity;
        // A model is a handful of levels deep at most; the bound keeps a
        // broken hierarchy from spinning.
        for _ in 0..64 {
            let parent = self.parents.get(walker).ok()?;
            walker = parent.parent();
            if let Ok(screen) = self.screens.get(walker) {
                return Some(Inherited::Screen(
                    screen.image.clone(),
                    screen.post,
                    screen.of_main,
                    screen.layer,
                ));
            }
            if let Ok(tint) = self.tints.get(walker) {
                return Some(Inherited::Tint(tint.0));
            }
            if let Ok(surface) = self.surfaces.get(walker) {
                return Some(Inherited::Role(surface.dressed()));
            }
        }
        None
    }
}

/// Draws every mesh that has just appeared in a model in that model's look.
/// The material libraries the dressing may write to. Each is optional: an
/// application without Bevy's asset plugins has none, and a mesh then keeps
/// whatever the loader gave it.
#[derive(SystemParam)]
struct DressingLibraries<'w> {
    solid: Option<ResMut<'w, bevy::asset::Assets<StandardMaterial>>>,
    ghosts: Option<ResMut<'w, bevy::asset::Assets<HolographicMaterial>>>,
    basic: Option<ResMut<'w, bevy::asset::Assets<BasicMaterial>>>,

    /// The scene's environment as one equirectangular image, for `envmap`
    /// models to mirror.
    equirect: Option<Res<'w, midori_plugin::SceneEquirect>>,
    /// The hand-made mip chains composed for `envmap = { mips }` nodes.
    mips: Option<Res<'w, EnvmapMipImages>>,
    /// The meshes themselves, to read their vertex layout: a line or point
    /// primitive carries no UV0, and `basic.wesl` samples `vertex.uv`.
    meshes: Option<Res<'w, bevy::asset::Assets<bevy::mesh::Mesh>>>,
}

/// The meshes that just appeared, the nodes that asked for Lambert shading,
/// and the links between them.
/// Every mesh with the Standard material it currently wears.
type EveryMesh<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Mesh3d,
        Option<&'static MeshMaterial3d<StandardMaterial>>,
    ),
    With<Mesh3d>,
>;

/// A mesh that just appeared: its entity, its mesh (for the vertex layout),
/// and the Standard material it currently wears.
type FreshMeshes<'w, 's> = Query<
    'w,
    's,
    (
        Entity,
        &'static Mesh3d,
        Option<&'static MeshMaterial3d<StandardMaterial>>,
    ),
    (Added<Mesh3d>, bevy::ecs::query::Without<WireframeOverlay>),
>;

#[derive(SystemParam)]
struct DressingSubjects<'w, 's> {
    fresh: FreshMeshes<'w, 's>,
    lambert_nodes: Query<'w, 's, Entity, With<ModelLambert>>,
    /// Nodes that asked for wireframe drawing; see `ModelConfig::wireframe`.
    wireframe_nodes: Query<'w, 's, (Entity, &'static ModelWireframe)>,
    /// Nodes that named a depth bias; see `ModelConfig::depth_bias`.
    depth_bias_nodes: Query<'w, 's, (Entity, &'static ModelDepthBias)>,
    /// The nodes marked non-casting; see `ModelNoShadowCast`.
    no_shadow_cast_nodes: Query<'w, 's, Entity, With<ModelNoShadowCast>>,
    /// Nodes that asked for the normal-material look.
    normal_material_nodes: Query<'w, 's, Entity, With<ModelNormalMaterial>>,
    /// The nodes that asked for the environment mirror, and what they asked.
    envmap_nodes: Query<'w, 's, (Entity, &'static ModelEnvmap)>,
    /// The nodes that asked for a clipping plane, and the plane they asked for.
    clip_nodes: Query<'w, 's, (Entity, &'static ModelClip)>,
    /// Every mesh with its Standard material, for the pass that runs when
    /// the environment arrives after the meshes did.
    every: EveryMesh<'w, 's>,
    /// The nodes that asked for the Phong mode, and what they asked for.
    phong_nodes: Query<'w, 's, (Entity, &'static ModelPhong)>,
    parents: Query<'w, 's, &'static ChildOf>,
    /// The scene's placed lamps in three.js's units, for the lit modes.
    placed: Query<'w, 's, (Entity, &'static midori_plugin::PlacedLight)>,
}

/// Gives every loaded 8-bit RGBA image its mip chain.
///
/// Bevy 0.20 generates mipmaps for no plain image at runtime — only the
/// offline compressed-asset processor does — so a glTF texture arrives with
/// one level while its sampler asks for `LinearMipmapLinear`. three.js's
/// WebGL renderer generates the chain (`generateMipmap`) for every
/// power-of-two texture by default. Measured on `webgl_raycaster_texture`: a
/// 1024-square UV grid on a receding plane read MAD 12.5 against three.js in
/// that region, with midori's horizontal high-frequency energy at 13.3 against
/// 7.1 — aliasing where three.js blurs. With the chain generated, the same
/// crop reads three.js's number (see the board).
///
/// Each level is the 2x2 box average of the one above it, which is what
/// `generateMipmap` does on every driver tested; an odd row or column
/// averages the pixels it has. The chain is stored tightly packed, mip-major,
/// Gives every loaded 8-bit RGBA image its mip chain.
///
/// Bevy 0.20 generates mipmaps for no plain image at runtime — only the
/// offline compressed-asset processor does — so a glTF texture arrives with
/// one level while its sampler asks for `LinearMipmapLinear`. three.js's
/// WebGL renderer generates the chain (`generateMipmap`) for every
/// power-of-two texture by default. Measured on `webgl_raycaster_texture`: a
/// 1024-square UV grid on a receding plane read MAD 12.5 against three.js in
/// that region, with midori's horizontal high-frequency energy at 13.3 against
/// 7.1 — aliasing where three.js blurs. With the chain generated, the same
/// crop reads three.js's number (see the board).
///
/// Each level is the 2x2 box average of the one above it, which is what
/// `generateMipmap` does on every driver tested; an odd row or column
/// averages the pixels it has. The chain is stored tightly packed, mip-major,
/// which is the layout `create_texture_with_data` reads.
///
/// The scan is read-only and names the candidates; only those are taken
/// mutably. `Assets::iter_mut` — what this did for eight rounds — marks
/// EVERY asset Modified on every iteration (`bevy_asset-0.20.1/src/assets.rs`,
/// `AssetsMutIterator::next`), so every GPU image was rebuilt every frame,
/// the still target included: the still copies the target before the draw,
/// and one frame in five it read a freshly rebuilt, blank one (the panorama
/// board's black frames, found in round 56). Asset events do not work
/// either: a glTF's embedded texture is loaded as an untracked sub-asset and
/// never announces itself (measured: two 1x1 placeholders announced, the
/// 1024-square texture never). So the scan stays, and `get_mut` marks only
/// the image it converts, once.
pub fn mip_chain(rgba: &[u8], width: u32, height: u32) -> (Vec<u8>, u32) {
    let mut data = Vec::with_capacity(rgba.len() * 4 / 3);
    data.extend_from_slice(rgba);
    let (mut w, mut h) = (width, height);
    let mut level = rgba.to_vec();
    let mut levels = 1;
    // wgpu caps a texture's levels at floor(log2(max(w, h))) + 1.
    let max_levels = 32 - width.max(height).leading_zeros();
    while (w > 1 || h > 1) && levels < max_levels {
        let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
        let mut next = vec![0u8; (nw * nh * 4) as usize];
        for y in 0..nh {
            for x in 0..nw {
                let mut sum = [0u32; 4];
                let mut count = 0u32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let (sx, sy) = (x * 2 + dx, y * 2 + dy);
                        if sx < w && sy < h {
                            let i = ((sy * w + sx) * 4) as usize;
                            for c in 0..4 {
                                sum[c] += level[i + c] as u32;
                            }
                            count += 1;
                        }
                    }
                }
                let o = ((y * nw + x) * 4) as usize;
                for c in 0..4 {
                    next[o + c] = ((sum[c] + count / 2) / count) as u8;
                }
            }
        }
        data.extend_from_slice(&next);
        level = next;
        w = nw;
        h = nh;
        levels += 1;
    }
    (data, levels)
}

fn give_images_their_mipmaps(
    images: Option<ResMut<bevy::asset::Assets<bevy::image::Image>>>,
    paths: Option<Res<bevy::asset::AssetServer>>,
) {
    let (Some(mut images), Some(paths)) = (images, paths) else {
        return;
    };
    // A read-only pass names the candidates; only those are taken mutably.
    // `Assets::iter_mut` — what this did for eight rounds — marks EVERY asset
    // Modified on every iteration (`bevy_asset-0.20.1/src/assets.rs`,
    // AssetsMutIterator::next), so every GPU image was rebuilt every frame,
    // the still target included: the still copies the target before the draw,
    // and one frame in five it read a freshly rebuilt, blank one (the
    // panorama board's black frames, round 56). Asset events do not work
    // either: a glTF's embedded texture is loaded as an untracked
    // sub-asset and never announces itself (measured: two 1x1 placeholders
    // announced, the 1024-square texture never). So the scan stays, and
    // `get_mut` marks only the image it converts, once.
    //
    // Only images that CAME FROM SOMEWHERE are candidates — a file, or the
    // skybox's labelled composition. An image made in code and rewritten at
    // runtime (egui's font atlas) must never be touched: a chain would be
    // built once, the atlas would then overwrite `data` with one level
    // under a level count above one, and the panel stopped drawing (the
    // editor lane, round 56).
    let candidates: Vec<bevy::asset::AssetId<bevy::image::Image>> = images
        .iter()
        .filter(|(id, image)| {
            wants_a_mip_chain(image) && (paths.get_path(*id).is_some() || is_the_skybox(image))
        })
        .map(|(id, _)| id)
        .collect();
    for id in candidates {
        let Some(mut image) = images.get_mut(id) else {
            continue;
        };
        give_an_image_its_mipmaps(&mut image);
    }
}

fn is_the_skybox(image: &bevy::image::Image) -> bool {
    image.texture_descriptor.label == Some(midori_plugin::SKYBOX_LABEL)
}

/// Whether an image is one [`give_an_image_its_mipmaps`] would change: a
/// sampled, non-attachment, single-level, 8-bit RGBA image with pixels.
/// COPY_DST is no exclusion — the glTF loader gives every texture COPY_DST
/// (measured: the raycaster board's 1024-square texture carries COPY_SRC |
/// COPY_DST | TEXTURE_BINDING), and excluding it took the board back to its
/// no-mipmap number. A 4-byte image is a placeholder (glTF textures arrive
/// as one before their pixels); the scan picks them up on a later frame.
fn wants_a_mip_chain(image: &bevy::image::Image) -> bool {
    use bevy::render::render_resource::TextureUsages;
    let usage = image.texture_descriptor.usage;
    image.texture_descriptor.mip_level_count == 1
        && usage.contains(TextureUsages::TEXTURE_BINDING)
        && !usage.contains(TextureUsages::RENDER_ATTACHMENT)
        && matches!(
            image.texture_descriptor.format,
            bevy::render::render_resource::TextureFormat::Rgba8UnormSrgb
                | bevy::render::render_resource::TextureFormat::Rgba8Unorm
        )
        && image.texture_descriptor.size.depth_or_array_layers == 1
        && image.data.as_ref().is_some_and(|data| data.len() > 4)
}

/// [`give_images_their_mipmaps`]'s work on one image.
fn give_an_image_its_mipmaps(image: &mut bevy::image::Image) {
    if !wants_a_mip_chain(image) {
        return;
    }
    let Some(data) = image.data.take() else {
        return;
    };
    let (w, h) = (image.width(), image.height());
    if w < 2 && h < 2 {
        image.data = Some(data);
        return;
    }
    let (chain, levels) = mip_chain(&data, w, h);
    image.data = Some(chain);
    image.texture_descriptor.mip_level_count = levels;
}

/// Puts a lit-mode material on a mesh in place of its Standard one, and
/// announces the texture it samples as a scene image: the still tool waits
/// for images by handle (`SceneImage`), and a glTF's external image is not
/// something the asset root's `Loaded` state waits for — once the Standard
/// material is gone the CLI could no longer see the handle, so it is named
/// here. Measured: the panorama board captured a fallback-texture frame two
/// times in eight under `--frames 0` before this.
fn swap_for_the_lit_mode(
    mut commands: Commands<'_, '_>,
    entity: Entity,
    texture: Option<bevy::asset::Handle<bevy::image::Image>>,
    handle: bevy::asset::Handle<BasicMaterial>,
) {
    if let Some(texture) = texture {
        commands.spawn(midori_plugin::SceneImage(texture));
    }
    // `MeshMaterial3d<A>` and `MeshMaterial3d<B>` are different components;
    // the Standard one has to go.
    commands
        .entity(entity)
        .remove::<MeshMaterial3d<StandardMaterial>>()
        .insert(MeshMaterial3d(handle));
}

/// The texture a mesh's Standard material samples, for [`swap_for_the_lit_mode`].
fn texture_of(
    library: Option<&bevy::asset::Assets<StandardMaterial>>,
    existing: Option<&MeshMaterial3d<StandardMaterial>>,
) -> Option<bevy::asset::Handle<bevy::image::Image>> {
    library
        .and_then(|library| existing.and_then(|material| library.get(material)))
        .and_then(|material| material.base_color_texture.clone())
}

fn dress_new_meshes(
    mut commands: Commands,
    mut materials: ResMut<ModelMaterials>,
    mut libraries: DressingLibraries,
    subjects: DressingSubjects,
    looks: Looks,
    hemisphere: Option<Res<midori_plugin::HemisphereFill>>,
    headlight: Option<Res<midori_plugin::HeadlightFill>>,
) {
    // The placed lamps, in entity order so two runs bake the same list.
    let mut lamps: Vec<_> = subjects
        .placed
        .iter()
        .map(|(entity, lamp)| (entity.index(), lamp.clone()))
        .collect();
    lamps.sort_by_key(|(index, _)| *index);
    let lamps: Vec<midori_plugin::PlacedLight> = lamps.into_iter().map(|(_, lamp)| lamp).collect();
    // Two things the PBR shader does around its unlit gate that `basic.wesl`
    // cannot, each owned by the scene rather than the material: fog (only
    // under a camera's DistanceFog) and lightmaps (driven by a mesh's
    // Lightmap component). The shortcut is safe exactly while neither exists.
    let scene_blocks_basic =
        !looks.fogged_cameras.is_empty() || !looks.lightmapped_meshes.is_empty();
    let lambert_roots: Vec<Entity> = subjects.lambert_nodes.iter().collect();
    let wireframe_roots: Vec<(Entity, WireframeWish)> = subjects
        .wireframe_nodes
        .iter()
        .map(|(entity, wish)| (entity, wish.0))
        .collect();
    let normal_material_roots: Vec<Entity> = subjects.normal_material_nodes.iter().collect();
    let no_shadow_cast_roots: Vec<Entity> = subjects.no_shadow_cast_nodes.iter().collect();
    let depth_bias_roots: Vec<(Entity, f32)> = subjects
        .depth_bias_nodes
        .iter()
        .map(|(entity, marker)| (entity, marker.0))
        .collect();
    let clip_roots: Vec<(Entity, ClipSpec)> = subjects
        .clip_nodes
        .iter()
        .map(|(entity, wish)| (entity, wish.0.clone()))
        .collect();
    let envmap_roots: Vec<(Entity, EnvmapSpec)> = subjects
        .envmap_nodes
        .iter()
        .map(|(entity, wish)| (entity, wish.0.clone()))
        .collect();
    let phong_marked: Vec<(Entity, PhongSpec)> = subjects
        .phong_nodes
        .iter()
        .map(|(entity, wish)| (entity, wish.0))
        .collect();
    // The clipping plane this mesh answers to, if its node's chain asks for
    // one: three.js puts `clippingPlanes` on the material.
    let clip_of = |entity: Entity| -> Option<(Vec<[f32; 4]>, bool)> {
        clip_roots
            .iter()
            .find(|(root, _)| {
                std::iter::successors(Some(entity), |e| {
                    subjects.parents.get(*e).ok().map(ChildOf::parent)
                })
                .any(|e| e == *root)
            })
            .map(|(_, spec)| (spec.rows(), spec.intersection()))
    };
    // The meshes to dress: those that just appeared, and — once — every mesh
    // when the environment image has just arrived: an `envmap` node whose
    // meshes came first sat unmirrored until then.
    let environment_arrived = libraries
        .equirect
        .as_ref()
        .is_some_and(bevy::ecs::change_detection::DetectChanges::is_added)
        || libraries
            .mips
            .as_ref()
            .is_some_and(bevy::ecs::change_detection::DetectChanges::is_changed);
    let mut to_dress: Vec<_> = subjects.fresh.iter().collect();
    if environment_arrived {
        to_dress.extend(subjects.every.iter().filter(|(entity, _, _)| {
            std::iter::successors(Some(*entity), |e| {
                subjects.parents.get(*e).ok().map(ChildOf::parent)
            })
            .any(|e| envmap_roots.iter().any(|(root, _)| *root == e))
        }));
    }
    for (entity, mesh3d, existing) in to_dress {
        // A wireframe node marks its meshes with Bevy's `Wireframe`
        // component and leaves the material alone: wireframe is a renderer
        // pass, not a material property (three.js draws it from the material,
        // but the picture is the same). Done before the shader gate so a
        // wireframe mesh without UV0 still gets its line pass.
        let wireframe_wish = wireframe_roots
            .iter()
            .find(|(root, _)| {
                std::iter::successors(Some(entity), |e| {
                    subjects.parents.get(*e).ok().map(ChildOf::parent)
                })
                .any(|e| e == *root)
            })
            .map(|(_, wish)| *wish);
        let node_bias = depth_bias_roots
            .iter()
            .find(|(root, _)| {
                std::iter::successors(Some(entity), |e| {
                    subjects.parents.get(*e).ok().map(ChildOf::parent)
                })
                .any(|e| e == *root)
            })
            .map(|(_, bias)| *bias)
            .unwrap_or(0.0);
        if let Some(wish) = wireframe_wish {
            // Bevy's marker makes a mesh draw ONLY its lines: the shaded
            // surface is gone the moment it is attached. three.js's
            // `wireframe: true` is the same for a lone mesh — but its
            // examples stack a line copy on an untouched solid one, and the
            // overlay form reproduces that: the line mesh is a child, and the
            // parent keeps its surface.
            if wish.keeps_the_surface() {
                commands.spawn((
                    Mesh3d(mesh3d.0.clone()),
                    Transform::default(),
                    Visibility::Inherited,
                    bevy::pbr::wireframe::Wireframe,
                    WireframeOverlay,
                    ChildOf(entity),
                ));
            } else {
                commands
                    .entity(entity)
                    .insert(bevy::pbr::wireframe::Wireframe);
            }
        }
        // Only a mesh with UV0 can take this shader: lines and points (glTF
        // modes 1 and 0) have no `uv` in their vertex layout, and converting
        // one fails the whole shader module. Such a mesh stays on the PBR
        // path, which handles it (including COLOR_0 vertex colours through
        // bevy_pbr's own VERTEX_COLORS def).
        // A source depth bias is carried per material (round 104): a transparent
        // line mesh at the same depth as its solid wins the tie.
        // A node marked `shadow_cast = false` takes its meshes out of the
        // shadow maps (three.js leaves `castShadow` off unless asked). The
        // meshes keep drawing and receiving; only their cubemap depth is
        // skipped — a closed room's own walls otherwise shade the whole
        // interior into shadow (the pointlight shadowmap example, round 276).
        let casts_no_shadow = no_shadow_cast_roots.iter().any(|root| {
            std::iter::successors(Some(entity), |e| {
                subjects.parents.get(*e).ok().map(ChildOf::parent)
            })
            .any(|e| e == *root)
        });
        if casts_no_shadow {
            commands.entity(entity).insert(bevy::light::NotShadowCaster);
        }
        let carried_bias = existing
            .and_then(|material3d| {
                libraries
                    .solid
                    .as_deref()
                    .and_then(|l| l.get(&material3d.0))
            })
            .map(|standard| standard.depth_bias)
            .unwrap_or(0.0);
        let lacks_uv = libraries
            .meshes
            .as_ref()
            .and_then(|meshes| meshes.get(mesh3d))
            .is_some_and(|mesh| !mesh.contains_attribute(bevy::mesh::Mesh::ATTRIBUTE_UV_0));
        if lacks_uv {
            // A line primitive is the one mesh without UV0 that has a colour
            // to keep: its material's `base_color`. On the PBR path bevy_pbr
            // shades a line by its lighting and the colour never shows (the
            // fbx-nurbs board: five blue curves, all drawn white). The unlit
            // conversion needs no UV — nothing is sampled — so a line takes
            // it here and stops; a tinted node keeps its tint (the tint arm
            // below colours lines already, measured round 260).
            //
            // A TRIANGLE mesh without UV0 used to stop here too, when the
            // lit modes' shader read `vertex.uv` unguarded and a UV-less
            // conversion failed the whole module (the pcss board's
            // black-line incident, round 257). The shader's base sample has
            // been behind `@if(VERTEX_UVS_A)` since — without UVs it samples
            // the fallback white — so a UV-less triangle now falls through
            // to the branches below like any other mesh. `is_line` keeps
            // the carve-out for exactly the topology the incident was about
            // (a line helper converted by a world node's phong mark, round
            // 257). Measured round 275: the 1000-suzanne board's heads (no
            // TEXCOORD_0, the exporter omits it for a vertex-colour Phong)
            // took the normal mode here; the lines and points boards are
            // unchanged.
            let is_line = libraries
                .meshes
                .as_ref()
                .and_then(|meshes| meshes.get(mesh3d))
                .is_some_and(|mesh| {
                    matches!(
                        mesh.primitive_topology(),
                        bevy::mesh::PrimitiveTopology::LineList
                            | bevy::mesh::PrimitiveTopology::LineStrip
                    )
                });
            if is_line {
                if looks.inherited(entity).is_none()
                    && let Some(standard) = existing
                    && let Some(basic_library) = libraries.basic.as_deref_mut()
                {
                    let handle = basic_library.add(BasicMaterial::lines_from_standard(
                        libraries
                            .solid
                            .as_deref()
                            .and_then(|l| l.get(&standard.0))
                            .unwrap_or(&bevy::pbr::StandardMaterial::default()),
                    ));
                    swap_for_the_lit_mode(commands.reborrow(), entity, None, handle);
                }
                // Lines and points keep the carve-out (see above); only a
                // triangle falls through to the branches below.
                continue;
            }
        }
        // The clipping plane this mesh's node (or an ancestor) named, if any.
        let clip_plane = clip_of(entity);
        // A UV-less TRIANGLE reached here falls through to the lit branches
        // like any other mesh (see the lacks_uv gate above); the shader's
        // base sample is guarded.
        // one fails the whole shader module (webgl_shadowmap_pcss's camera
        // helper did — twice: opening the gate for COLOR_0 meshes let the
        // world node's phong mark convert the helper too, which rendered its
        // vertex colours as black lines over the whole board). A COLOR_0 mesh
        // that wants the lit modes ships a zeroed UV0 instead, and the
        // fragment's `@if(VERTEX_UVS_A)` sample stands in white where the
        // texture has no say.
        let lambert_marked = !lambert_roots.is_empty()
            && std::iter::successors(Some(entity), |e| {
                subjects.parents.get(*e).ok().map(ChildOf::parent)
            })
            .any(|e| lambert_roots.contains(&e));
        let envmap_spec: Option<&EnvmapSpec> = envmap_roots
            .iter()
            .find(|(root, _)| {
                std::iter::successors(Some(entity), |e| {
                    subjects.parents.get(*e).ok().map(ChildOf::parent)
                })
                .any(|e| e == *root)
            })
            .map(|(_, spec)| spec);
        // Nothing in a scene refuses the lit modes any more on light grounds:
        // point and spot lamps are drawn by `basic.wesl` in three.js's units
        // (round 45), the sun's shadow too (round 51), and a placed lamp's
        // shadow through Bevy's own lookups (round 56). The flag stays as a
        // record of what the document asked for.
        let scene_blocks_lambert = false;
        // Phong is the same trade as Lambert — the highlight is drawn by
        // `basic.wesl`, which casts no shadow — so it takes the same guard.
        let phong = phong_marked.iter().find(|(root, _)| {
            std::iter::successors(Some(entity), |e| {
                subjects.parents.get(*e).ok().map(ChildOf::parent)
            })
            .any(|e| e == *root)
        });
        if let Some((_, wish)) = phong
            && !scene_blocks_lambert
            && looks.inherited(entity).is_none()
        {
            let converted = match (libraries.solid.as_deref(), libraries.basic.as_deref_mut()) {
                (Some(standard_library), Some(basic_library)) => existing
                    .and_then(|handle| standard_library.get(handle))
                    .map(|material| {
                        basic_library.add(
                            headlight
                                .iter()
                                .fold(
                                    hemisphere.iter().fold(
                                        BasicMaterial::phong_from_standard(
                                            material,
                                            wish.as_linear(),
                                            wish.shininess,
                                            carried_bias + node_bias,
                                        ),
                                        |made, fill| made.with_hemisphere(fill),
                                    ),
                                    |made, fill| made.with_headlight(fill),
                                )
                                .with_placed_lights(&lamps)
                                .with_clips(
                                    clip_plane.as_ref().map(|(list, i)| (list.as_slice(), *i)),
                                )
                                .vertex_colored(),
                        )
                    }),
                _ => None,
            };
            if let Some(handle) = converted {
                let texture = texture_of(libraries.solid.as_deref(), existing);
                swap_for_the_lit_mode(commands.reborrow(), entity, texture, handle);
                continue;
            }
        }
        if lambert_marked && !scene_blocks_lambert && looks.inherited(entity).is_none() {
            // The second mode of the same material type, not a third type:
            // see `MidoriPlugin::build` for why there are two and no more.
            let converted = match (libraries.solid.as_deref(), libraries.basic.as_deref_mut()) {
                (Some(standard_library), Some(basic_library)) => existing
                    .and_then(|handle| standard_library.get(handle))
                    .map(|material| {
                        basic_library.add(
                            headlight
                                .iter()
                                .fold(
                                    hemisphere.iter().fold(
                                        BasicMaterial::lambert_from_standard(material),
                                        |made, fill| made.with_hemisphere(fill),
                                    ),
                                    |made, fill| made.with_headlight(fill),
                                )
                                .with_placed_lights(&lamps)
                                .with_clips(
                                    clip_plane.as_ref().map(|(list, i)| (list.as_slice(), *i)),
                                )
                                .vertex_colored(),
                        )
                    }),
                _ => None,
            };
            if let Some(handle) = converted {
                let texture = texture_of(libraries.solid.as_deref(), existing);
                swap_for_the_lit_mode(commands.reborrow(), entity, texture, handle);
                continue;
            }
        }
        // The environment mirror (`envmap = true`): every mesh under the node
        // becomes mode ENVMAP over the scene's equirectangular environment —
        // three.js's `envMap` on a Basic material, a pure reflection. It takes
        // the mesh whatever its material: the reflection IS the material. A
        // scene without an environment yet leaves the mesh as it is; the
        // node mounts again when one arrives (`redress_changed`).
        // The image mirrored: the scene's environment, or the node's own
        // hand-made chain once composed.
        let envmap_image = envmap_spec.and_then(|spec| match spec {
            EnvmapSpec::Scene(true) => libraries
                .equirect
                .as_deref()
                .map(|equirect| equirect.0.clone()),
            EnvmapSpec::Scene(false) => None,
            EnvmapSpec::Mips { mips } => libraries
                .mips
                .as_deref()
                .and_then(|made| made.0.get(&mips_key(mips)).cloned()),
        });
        if let Some(environment) = envmap_image
            && looks.inherited(entity).is_none()
        {
            let handle = libraries.basic.as_deref_mut().map(|library| {
                library.add(
                    BasicMaterial::envmap(environment)
                        .with_clips(clip_plane.as_ref().map(|(list, i)| (list.as_slice(), *i)))
                        .vertex_colored(),
                )
            });
            if let Some(handle) = handle {
                swap_for_the_lit_mode(commands.reborrow(), entity, None, handle);
                continue;
            }
        }
        // A normal-material node takes the mode-3 look whatever its own
        // material says (three.js picks MeshNormalMaterial per mesh, and the
        // examples use it for helpers).
        let wants_normal_material = normal_material_roots.iter().any(|root| {
            std::iter::successors(Some(entity), |e| {
                subjects.parents.get(*e).ok().map(ChildOf::parent)
            })
            .any(|e| e == *root)
        });
        if wants_normal_material
            && looks.inherited(entity).is_none()
            && let Some(library) = libraries.basic.as_deref_mut()
        {
            let handle = library.add(BasicMaterial::normal_material());
            swap_for_the_lit_mode(commands.reborrow(), entity, None, handle);
            continue;
        }
        // Whether this mesh carries per-vertex colours (glTF COLOR_0).
        let carries_colour = libraries
            .meshes
            .as_ref()
            .and_then(|meshes| meshes.get(mesh3d))
            .is_some_and(|mesh| mesh.contains_attribute(bevy::mesh::Mesh::ATTRIBUTE_COLOR));
        if !scene_blocks_basic && looks.inherited(entity).is_none() {
            let converted =
                match (
                    libraries.solid.as_deref_mut(),
                    libraries.basic.as_deref_mut(),
                ) {
                    (Some(standard_library), Some(basic_library)) => existing
                        .and_then(|handle| standard_library.get(handle))
                        .and_then(|material| BasicMaterial::from_standard(material, node_bias))
                        .map(|material| {
                            // A mesh with COLOR_0 multiplies its vertex colours
                            // into the albedo, as three.js's `vertexColors`
                            // does — bevy_pbr pushes VERTEX_COLORS for such a
                            // mesh, and this material's shader reads
                            // `vertex.color` under the same def. Without it
                            // the 500,000-point cloud rendered white (round
                            // 274: every point white, its own colours lost).
                            let material = if carries_colour {
                                material.vertex_colored()
                            } else {
                                material
                            };
                            basic_library.add(material.with_clips(
                                clip_plane.as_ref().map(|(list, i)| (list.as_slice(), *i)),
                            ))
                        }),
                    _ => None,
                };
            if let Some(handle) = converted {
                // One line for the whole run, not one per mesh: it says the
                // shortcut was actually taken, which no pixel proves on its
                // own (the standard material draws the same picture).
                if !materials.basic_taken {
                    materials.basic_taken = true;
                    bevy::log::info!(
                        "midori-model: an unlit opaque textured mesh took the basic path"
                    );
                }
                commands.entity(entity).insert(MeshMaterial3d(handle));
                continue;
            }
        }
        let Some(look) = looks.inherited(entity) else {
            continue;
        };
        // Each look takes the one library its material is made in. A world
        // without that library (a document check, or an application that
        // never added Bevy's asset plugins) has nothing to dress it with, and
        // that look is skipped — only that look: a flat tint never needed the
        // ghost's library, and must not wait on it.
        match look {
            // The screen: unlit, the offscreen image as the texture, double
            // sided — the skybox material's shape with another image on it.
            // Only the basic library is needed, and a mesh without UVs cannot
            // take it (the gate above already let such a mesh through only as
            // a line or a point, which never gets here).
            Inherited::Screen(image, post, of_main, layer) => {
                let Some(library) = libraries.basic.as_deref_mut() else {
                    continue;
                };
                // The pass over the image when the document names one, the
                // image as it is otherwise.
                let material = match post {
                    Some((PostPass::DotScreen, params)) => {
                        BasicMaterial::dot_screen(image, params.scale, params.angle, [1.0, 1.0])
                    }
                    Some((PostPass::RgbShift, params)) => {
                        BasicMaterial::rgb_shift(image, params.scale, params.angle)
                    }
                    None => BasicMaterial::skybox(image),
                };
                let handle = library.add(material);
                // A screen showing the MAIN view lives on render layer 1: the
                // main camera draws layer 0 only, so it never draws the view
                // it is being drawn into. Any other screen stays on layer 0 —
                // the main camera may look at it, which is the whole point.
                // The main camera draws layer 0 only: a screen showing the
                // main view is forced onto layer 1 whatever the document
                // says, so it never draws the view it is being drawn into.
                let layers = bevy::camera::visibility::RenderLayers::layer(if of_main {
                    1
                } else {
                    layer.min(15) as usize
                });
                commands
                    .entity(entity)
                    .insert((MeshMaterial3d(handle), layers));
            }
            Inherited::Tint(color) => {
                let Some(library) = libraries.solid.as_deref_mut() else {
                    continue;
                };
                let handle = materials.flat(color, library);
                commands.entity(entity).insert(MeshMaterial3d(handle));
            }
            Inherited::Role(dressed) if dressed.surface == Surface::Holographic => {
                let Some(library) = libraries.ghosts.as_deref_mut() else {
                    continue;
                };
                let handle = materials.ghost(dressed, library);
                // The loader put a StandardMaterial on this mesh; leaving it
                // there while also inserting a HolographicMaterial leaves the
                // renderer free to pick either (measured: with a third
                // material type registered it picked the grey default).
                commands
                    .entity(entity)
                    .remove::<MeshMaterial3d<StandardMaterial>>()
                    .insert(MeshMaterial3d::<HolographicMaterial>(handle));
            }
            Inherited::Role(dressed) => {
                let Some(library) = libraries.solid.as_deref_mut() else {
                    continue;
                };
                let Some(handle) = materials.solid(dressed, library) else {
                    continue;
                };
                if dressed.surface == Surface::Shell {
                    // A housing never casts a solid shadow (see `dress`).
                    commands.entity(entity).insert(bevy::light::NotShadowCaster);
                }
                commands.entity(entity).insert(MeshMaterial3d(handle));
            }
        }
    }
}

/// Moves every holographic ghost to the scene's clock.
///
/// The clock is the scene's own ([`SceneClock`]), not the wall: a still at
/// `--at 2` is then the picture of second two. A material already standing
/// there is left alone, so a pinned clock costs nothing per frame.
/// Re-aim the directional lights a glTF scene carries.
///
/// `bevy_gltf` spawns a `KHR_lights_punctual` directional with its colour and
/// illuminance and `..Default::default()` (bevy_gltf 0.20.1,
/// `src/loader/mod.rs` 1766-1790): it never reads the node's transform, so
/// every embedded directional points along Bevy's default `-Z` no matter where
/// the GLB put it. The spec says a directional shines from the node's position
/// toward its target (the origin by default).
///
/// Measured on the real binary (round 208): bevy_gltf puts the glTF node's
/// transform on a PARENT entity and spawns the light itself at the origin
/// beneath it, so the position to aim from is the light's parent's
/// `Transform::translation`, read while the light is still local — a
/// `GlobalTransform` at `Added` time is not propagated yet (it read (0,0,0)).
/// This system walks each glTF-rooted `DirectionalLight` (an ancestor carries
/// `WorldAssetRoot`), reads the parent's translation, and writes back only the
/// rotation that points the light's `-Z` from that position at the origin. A
/// light at the origin names no direction and is left alone. Scene-document
/// lights are not under a `WorldAssetRoot` and are untouched: `midori-light`
/// already turns those.
#[allow(clippy::type_complexity)]
fn aim_embedded_directionals(
    roots: Query<(), With<WorldAssetRoot>>,
    lights: Query<
        (Entity, &ChildOf),
        (
            With<bevy::light::DirectionalLight>,
            Added<bevy::light::DirectionalLight>,
        ),
    >,
    parents: Query<&ChildOf>,
    transforms: Query<&Transform>,
    mut commands: Commands,
) {
    // Only the frame a light appears in: bevy_gltf spawns the whole scene at
    // once, and re-aiming every frame would fight the transform propagation.
    for (entity, child_of) in &lights {
        // Walk up: an embedded light is a descendant of a model's asset root.
        let mut walker = child_of.parent();
        let mut embedded = false;
        for _ in 0..64 {
            if roots.contains(walker) {
                embedded = true;
                break;
            }
            let Ok(parent) = parents.get(walker) else {
                break;
            };
            walker = parent.parent();
        }
        if !embedded {
            continue;
        }
        let Ok(position) = transforms.get(child_of.parent()).map(|t| t.translation) else {
            continue;
        };
        if position.length_squared() < f32::EPSILON {
            continue; // at the origin: no direction to name
        }
        let aim = Transform::from_translation(position)
            .looking_at(bevy::math::Vec3::ZERO, bevy::math::Vec3::Y)
            .rotation;
        commands
            .entity(entity)
            .insert(Transform::from_rotation(aim));
    }
}

fn advance_ghosts(
    clock: Option<Res<SceneClock>>,
    ghosts: Option<ResMut<bevy::asset::Assets<HolographicMaterial>>>,
) {
    let (Some(clock), Some(mut ghosts)) = (clock, ghosts) else {
        return;
    };
    let seconds = clock.seconds as f32;
    let stale: Vec<bevy::asset::AssetId<HolographicMaterial>> = ghosts
        .iter()
        .filter(|(_, ghost)| ghost.seconds() != seconds)
        .map(|(id, _)| id)
        .collect();
    for id in stale {
        if let Some(mut ghost) = ghosts.get_mut(id) {
            ghost.set_seconds(seconds);
        }
    }
}

/// The `AnimationPlayer` inside this model node's subtree, if there is one.
///
/// bevy_gltf mounts the player on the glTF scene's own root, and that root is
/// spawned INTO the model node's subtree (the model slot holds the
/// `WorldAssetRoot`). The player is therefore a DESCENDANT of the model node,
/// and a scene with two animated models has two players — each must be
/// reached only from its own model, or one model's clip would drive the
/// other's skeleton. Extracted from the system so a test can build the
/// hierarchy and ask who would be found. The first cut walked UP the parents,
/// found nothing, and fell back to the model node itself — where the player
/// query fails and the clip is skipped, so the animation never played at all.
/// (The old branch read `players.iter().next().map(|_| *player_entity.iter()
/// .next().unwrap_or(&entity)).unwrap_or(entity)`, and `player_entity` was
/// `None` on that path, so the whole expression was always `entity`: the
/// world-wide scan was a condition, never a source.)
fn player_in_subtree(
    model: bevy::ecs::entity::Entity,
    children: &Query<&bevy::ecs::hierarchy::Children>,
    players: &Query<&bevy::animation::AnimationPlayer>,
    // The asset boundaries: a `model.gltf` node may hold another model's node
    // (the envelope allows children), and that child's slot carries its own
    // `WorldAssetRoot`. The walk has to stop there, the way
    // `aim_embedded_directionals` does for its lights, or a nested model's
    // player would be reached from outside and drive the wrong skeleton — the
    // exact failure this lookup exists to prevent.
    roots: &Query<(), With<WorldAssetRoot>>,
) -> Option<bevy::ecs::entity::Entity> {
    // Each entry remembers whether the walk has already passed this model's
    // own asset root. The first `WorldAssetRoot` on a path is where THIS
    // model's asset lives and the player is inside it; a SECOND one is a
    // model nested in this one, whose subtree belongs to that model.
    let mut frontier: Vec<(bevy::ecs::entity::Entity, bool)> = children
        .get(model)
        .ok()?
        .iter()
        .copied()
        .map(|child| (child, false))
        .collect();
    while let Some((candidate, passed_root)) = frontier.pop() {
        if players.contains(candidate) {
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

/// Plays the glTF clip each `ModelAnimation` names, with the pose pinned to
/// the scene clock: every frame the player seeks to the clock's seconds, so
/// a still at `--at N` holds the clip's first N seconds and a profile
/// advances with the scene — the anim.track philosophy carried over.
#[allow(clippy::too_many_arguments)]
/// Seeks every playing clip to the scene clock and hands it its weight.
///
/// three.js's `setEffectiveWeight`: the share this clip takes of the pose. One
/// clip at weight 0.5 reads whole in three.js too (its mixer normalises a
/// single action), and a weight of zero holds the pose rather than stopping —
/// same here. Extracted so a test can build a player and read the weight back
/// off the active animation: the component carrying the number is not evidence
/// that the player ever saw it (the mutation lane put the mount default back
/// and deleted this call, and every test stayed green).
fn seek_clip(player: &mut bevy::animation::AnimationPlayer, seconds: f32, weight: f64) {
    player.pause_all();
    for (_, active) in player.playing_animations_mut() {
        active.seek_to(seconds);
        active.set_weight(weight as f32);
    }
}
#[allow(clippy::too_many_arguments)]
fn play_model_animations(
    mut commands: Commands,
    mut graphs: ResMut<ModelAnimationGraphs>,
    mut graph_assets: Option<ResMut<bevy::asset::Assets<bevy::animation::graph::AnimationGraph>>>,
    gltfs: Option<Res<bevy::asset::Assets<bevy::gltf::Gltf>>>,
    clock: Option<Res<midori_plugin::SceneClock>>,
    marked: Query<(bevy::ecs::entity::Entity, &ModelAnimation)>,
    // The lookup asks only whether an entity HAS a player, which needs a
    // read-only query — and a writable one beside it would be B0001 (the same
    // component borrowed both ways). A ParamSet keeps the pair disjoint; the
    // walk borrows the read-only half, the play borrows the writable one.
    mut players: ParamSet<(
        Query<&bevy::animation::AnimationPlayer>,
        Query<&mut bevy::animation::AnimationPlayer>,
    )>,
    // The model's asset is spawned INTO its subtree, so the player bevy_gltf
    // mounts on the glTF scene root is a descendant — the walk needs the
    // hierarchy, not the parent links.
    children: Query<&bevy::ecs::hierarchy::Children>,
    // Where each model's asset starts: the walk stops at another model's
    // root so a nested model's player is never reached from outside.
    roots: Query<(), With<WorldAssetRoot>>,
    server: Option<Res<bevy::asset::AssetServer>>,
) {
    let (Some(graph_assets), Some(gltfs), Some(clock), Some(server)) = (
        graph_assets.as_mut(),
        gltfs.as_deref(),
        clock.as_deref(),
        server.as_deref(),
    ) else {
        // the bare app (no asset server, no clock) has nothing to play
        return;
    };
    for (entity, mark) in &marked {
        // the clip handle: the named animation of any loaded glTF whose name
        // is the requested one
        let clip_handle = gltfs
            .iter()
            .find_map(|(_, gltf)| gltf.named_animations.get(mark.clip.as_str()).cloned());
        let Some(clip_handle) = clip_handle else {
            // The Gltf asset may have been unloaded (bevy's dependency
            // tracker drops it when the WorldAsset loader drops its handle),
            // which takes the clips with it. Re-issue the load each frame from
            // the model's own path: bevy's asset server dedups by path, so the
            // re-issues are cheap until the load lands. The handle is dropped
            // on purpose — the load request is what matters here; the node's
            // SceneGltfSource holds a strong handle once the asset lands.
            let _ = server.load::<bevy::gltf::Gltf>(mark.path.clone());
            continue;
        };
        // The player bevy_gltf mounts is a DESCENDANT of the model node (the
        // glTF scene root is spawned into the model's subtree), and there is one
        // per model.
        let Some(player_entity) = player_in_subtree(entity, &children, &players.p0(), &roots)
        else {
            continue;
        };

        // fold the clip into a graph once per clip
        let (graph_handle, node_index) =
            graphs.graphs.entry(clip_handle.clone()).or_insert_with(|| {
                let (graph, node_index) =
                    bevy::animation::graph::AnimationGraph::from_clip(clip_handle.clone());
                (graph_assets.add(graph), node_index)
            });
        commands
            .entity(player_entity)
            .insert(bevy::animation::graph::AnimationGraphHandle(
                graph_handle.clone(),
            ));

        // Bind the ParamSet borrow to a local: `players.p1()` returns a fresh
        // guard each call, and holding a reference into a temporary would drop
        // it at the end of the statement.
        let mut write_players = players.p1();
        let Ok(mut player) = write_players.get_mut(player_entity) else {
            continue;
        };
        // the pose is the clip at the scene clock's seconds: start once, then
        // every frame pause all clips and seek each to the clock — the poses
        // are re-evaluated from the current positions, so a still holds the
        // frame and a profile advances with the scene
        let started = player.playing_animations().count() > 0;
        if !started {
            player.start(*node_index);
            bevy::log::warn!("DBG anim: STARTED clip {}", mark.clip);
        }
        seek_clip(&mut player, clock.seconds as f32, mark.weight);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use bevy::math::Vec3;

    #[test]
    fn a_relative_asset_is_resolved_against_the_scene() {
        let config = ModelConfig {
            asset: "cube.glb".into(),
            color: Some(ColorSpec::WHITE),
            material: None,
            shadow_cast: None,
            animation: None,
            animation_weight: 1.0,
            accent: None,
            offset: None,
            lambert: false,
            phong: None,
            clip: None,
            envmap: None,
            wireframe: None,
            depth_bias: 0.0,
            image: None,
            post: None,
            post_params: PostParams::default(),
            layer: None,
            normal_material: false,
            hover: None,
            time_scale: 1.0,
            scale: 1.0,
            scene: None,
            native: false,
            rotate: [0.0, 0.0, 0.0],
        };
        assert_eq!(
            config.path(Path::new("/tmp/scenes")),
            PathBuf::from("/tmp/scenes/cube.glb")
        );
        let absolute = ModelConfig {
            asset: "/assets/cube.glb".into(),
            ..config.clone()
        };
        assert_eq!(
            absolute.path(Path::new("/tmp/scenes")),
            PathBuf::from("/assets/cube.glb")
        );
    }

    #[test]
    fn a_config_the_plugin_cannot_use_is_refused_by_name() {
        use midori_plugin::SceneDocument;

        let scene = |config: &str| {
            SceneDocument::parse(&format!(
                "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\n{config}\n"
            ))
            .unwrap()
        };
        // A key the plugin does not know is named, not ignored.
        let error =
            parse_config::<ModelConfig>(&scene("asset = \"a.glb\"\ncolour = \"#fff\"").nodes[0])
                .unwrap_err();
        assert!(error.to_string().contains("colour"), "{error}");
        // A scale that is not a positive number is refused with a reason.
        let config =
            parse_config::<ModelConfig>(&scene("asset = \"a.glb\"\nscale = 0.0").nodes[0]).unwrap();
        assert_eq!(config.scale, 0.0);
        // The default scale is the model as authored.
        let config = parse_config::<ModelConfig>(&scene("asset = \"a.glb\"").nodes[0]).unwrap();
        assert_eq!(config.scale, 1.0);
        assert_eq!(config.scene, None);
    }

    /// Mounts one `model.gltf` node — `body` is everything the document says
    /// after the node's `kind` — in a world with **no asset server**, knowing
    /// where the scene's files are. That is the world `midori validate` mounts
    /// into, and the world every test here uses.
    fn mount_node(body: &str, root: &Path) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        mount_node_with(body, root, |_| {})
    }

    /// `mount_node` into a world a test may seed first — the offscreen-image
    /// resource a screen needs, for one.
    fn mount_node_with(
        body: &str,
        root: &Path,
        seed: impl FnOnce(&mut bevy::ecs::world::World),
    ) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        use bevy::ecs::hierarchy::ChildSpawner;
        use midori_plugin::{PluginRegistry, SceneDocument, mount_nodes};

        let text = format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n{body}\n"
        );
        let scene = SceneDocument::parse(&text).unwrap();
        let mut registry = PluginRegistry::empty();
        registry.register(ModelPlugin::new()).unwrap();
        let mut world = bevy::ecs::world::World::new();
        world.insert_resource(midori_plugin::SceneAssets::new(root));
        seed(&mut world);
        let root_entity = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root_entity);
            mount_nodes(&mut spawner, &scene.nodes, &registry)
        };
        (world, mount)
    }

    /// `mount_config` into a world a test may seed first.
    fn mount_config_with(
        config: &str,
        root: &Path,
        seed: impl FnOnce(&mut bevy::ecs::world::World),
    ) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        mount_node_with(&format!("[nodes.config]\n{config}"), root, seed)
    }

    /// Mounts one model node that carries a transform and a config.
    fn mount_model(
        asset: &str,
        scale: f32,
        x: f32,
        root: &Path,
    ) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        mount_node(
            &format!(
                "[nodes.transform]\nx = {x}\n[nodes.config]\nasset = \"{asset}\"\ncolor = \"#58a6ff\"\nscale = {scale}"
            ),
            root,
        )
    }

    /// Mounts one model node whose `[nodes.config]` is written verbatim.
    fn mount_config(
        config: &str,
        root: &Path,
    ) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        mount_node(&format!("[nodes.config]\n{config}"), root)
    }

    /// A model's own turn lands on its slot, in radians, about the three axes
    /// in that order.
    ///
    /// The review that found this deleted the rotation from `mount` and from
    /// `refresh` and every lane stayed green: the importer's turns are a quarter
    /// turn of an axis-aligned cube, which the picture cannot show. So the
    /// rotation is asserted where it actually lives — the slot's `Transform`.
    #[test]
    fn an_animation_weight_outside_the_share_is_refused() {
        // The neighbours in this struct all refuse what a document can get
        // wrong (`hover`, `phong`, `time_scale`); this key had no check at all
        // — a negative or NaN weight reached bevy and a weight with no clip
        // beside it was silently ignored.
        // A scratch directory with the file the mount wants to find, the
        // shape the other tests here use (`mount_node` reads `<root>/<asset>`).
        let root = std::env::temp_dir().join(format!("midori-model-weight-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("anim-weight.glb"), gltf::testing::one_scene()).unwrap();
        for (body, expected) in [
            (
                "[nodes.config]\nasset = \"anim-weight\"\nanimation = \"Walk\"\nanimation_weight = 2.0",
                "a share of the mix, from 0 to 1",
            ),
            (
                "[nodes.config]\nasset = \"anim-weight\"\nanimation = \"Walk\"\nanimation_weight = -0.5",
                "a share of the mix, from 0 to 1",
            ),
            (
                "[nodes.config]\nasset = \"anim-weight\"\nanimation_weight = 0.5",
                "weighs an `animation` clip and nothing else",
            ),
        ] {
            let (_, mount) = mount_node(body, &root);
            assert_eq!(mount.issues.len(), 1, "{body}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{body}: {message}");
        }
        // And the default is full strength, so a document that says nothing
        // gets a clip at weight one.
        let config = parse_config::<ModelConfig>(
                        &midori_plugin::SceneDocument::parse(
                "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"a.glb\"\nanimation = \"Walk\"\n",
            )
            .unwrap()
            .nodes[0],
        )
        .unwrap();
        assert_eq!(config.animation_weight, 1.0);
    }
    #[test]
    fn the_document_weight_reaches_the_animation_mark() {
        // The mount's copy of `animation_weight` onto `ModelAnimation` — the
        // component the tick reads. The mount only inserts it when an asset
        // server exists (`validate` has none), so `animation_mark` is what a
        // test can read; a mutation that put `1.0` there in place of the
        // document's weight left every test green.
        let config = parse_config::<ModelConfig>(
            &midori_plugin::SceneDocument::parse(
                "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"w.glb\"\nanimation = \"Walk\"\nanimation_weight = 0.25",
            )
            .unwrap()
            .nodes[0],
        )
        .unwrap();
        let mark = config.animation_mark("w.glb".into());
        assert_eq!(mark.weight, 0.25, "the document's weight, not 1.0");
        assert_eq!(mark.clip, "Walk");
        // And a document that writes no weight gets the full one.
        let config = parse_config::<ModelConfig>(
            &midori_plugin::SceneDocument::parse(
                "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n[nodes.config]\nasset = \"w.glb\"\nanimation = \"Walk\"",
            )
            .unwrap()
            .nodes[0],
        )
        .unwrap();
        assert_eq!(config.animation_mark("w.glb".into()).weight, 1.0);
    }
    #[test]
    fn the_clip_weight_and_seek_reach_the_playing_animation() {
        // The tick's two wires into bevy's player, on a real `AnimationPlayer`:
        // the clock's seconds and the track's weight. A mutation lane deleted
        // the weight call and every test stayed green — the component carried
        // the number, and nobody checked it ever left the component.
        let mut player = bevy::animation::AnimationPlayer::default();
        player.start(bevy::animation::graph::AnimationNodeIndex::new(0));
        seek_clip(&mut player, 1.25, 0.5);
        let mut seen = 0;
        for (_, active) in player.playing_animations() {
            assert!(
                (active.seek_time() - 1.25).abs() < 1e-5,
                "the clip was seeked to the scene clock: {}",
                active.seek_time()
            );
            assert!(
                (active.weight() - 0.5).abs() < 1e-6,
                "and handed its weight: {}",
                active.weight()
            );
            seen += 1;
        }
        assert_eq!(seen, 1, "one clip was started, so one was found");
        // Zero weight holds the pose rather than stopping, as three.js's
        // `setEffectiveWeight(0)` does: the animation is still there.
        seek_clip(&mut player, 0.0, 0.0);
        assert_eq!(
            player.playing_animations().count(),
            1,
            "a weight of zero holds the pose; it does not stop the clip"
        );
    }
    #[test]
    fn the_player_is_found_in_the_models_own_subtree_and_nowhere_else() {
        // bevy_gltf mounts the player on the glTF scene's root, which is a
        // DESCENDANT of the model node (the slot holds the WorldAssetRoot).
        // The first cut walked UP from the model and never looked down; when
        // it found nothing it fell back to the model node itself, where the
        // player query fails and the clip is skipped — so the animation never
        // played. Two models each carry their own player, and each must find
        // only its own. The walk also stops at another model's asset root, so
        // a nested model's player is not reached from the outer model.
        let mut world = bevy::ecs::world::World::new();
        let make_model = |world: &mut bevy::ecs::world::World| {
            world
                .spawn_empty()
                .with_children(|model| {
                    model.spawn(ModelSlot).with_children(|slot| {
                        // the glTF scene root, where bevy_gltf puts the player
                        slot.spawn(bevy::animation::AnimationPlayer::default());
                    });
                })
                .id()
        };
        let left = make_model(&mut world);
        let right = make_model(&mut world);
        // A subtree with children but no player at all: must answer None, not
        // the model node itself. (The empty-subtree case exits at the first
        // `children.get` and never reaches the end of the walk, so a fallback
        // at the end of the walk survived every earlier assertion.)
        let no_player = world
            .spawn_empty()
            .with_children(|model| {
                model.spawn(ModelSlot).with_children(|slot| {
                    slot.spawn(Transform::default());
                });
            })
            .id();
        let bare = world.spawn_empty().id();
        // A model that holds another model inside it, and where the INNER one
        // has the player: the outer model must not reach it.
        // A model whose own asset holds a player, and which ALSO holds a
        // nested model (a second `WorldAssetRoot`) whose player must not be
        // reached. The outer one answers with its own player — the first
        // `WorldAssetRoot` on the path is this model's own asset.
        let with_nested = world
            .spawn_empty()
            .with_children(|model| {
                // this model's own asset root
                model
                    .spawn((ModelSlot, WorldAssetRoot::default()))
                    .with_children(|slot| {
                        slot.spawn(bevy::animation::AnimationPlayer::default());
                        // a nested model, whose own root holds another player
                        slot.spawn(ModelSlot).with_children(|nested| {
                            nested
                                .spawn(WorldAssetRoot::default())
                                .with_children(|inner| {
                                    inner.spawn(bevy::animation::AnimationPlayer::default());
                                });
                        });
                    });
            })
            .id();
        // And a model whose only player is behind a nested root: nothing here.
        let nested_only = world
            .spawn_empty()
            .with_children(|model| {
                model
                    .spawn((ModelSlot, WorldAssetRoot::default()))
                    .with_children(|slot| {
                        slot.spawn(ModelSlot).with_children(|nested| {
                            nested
                                .spawn(WorldAssetRoot::default())
                                .with_children(|inner| {
                                    inner.spawn(bevy::animation::AnimationPlayer::default());
                                });
                        });
                    });
            })
            .id();

        // The real function, through the real queries: a test against a
        // second implementation of the same walk would prove nothing about
        // the one the system runs (and did not — the mutation lane put the old
        // fallback back and stayed green). `SystemState` builds the queries
        // the system would have.
        let mut children_state = bevy::ecs::system::SystemState::<
            Query<&bevy::ecs::hierarchy::Children>,
        >::new(&mut world);
        let mut players_state = bevy::ecs::system::SystemState::<
            Query<&bevy::animation::AnimationPlayer>,
        >::new(&mut world);
        let mut roots_state =
            bevy::ecs::system::SystemState::<Query<(), With<WorldAssetRoot>>>::new(&mut world);
        let children = children_state.get(&world).unwrap();
        let players = players_state.get(&world).unwrap();
        let roots = roots_state.get(&world).unwrap();
        let (found_left, found_right) = (
            player_in_subtree(left, &children, &players, &roots),
            player_in_subtree(right, &children, &players, &roots),
        );
        // The answer has to be the ENTITY THAT CARRIES THE PLAYER, not merely
        // something. The first cut answered the model node itself (an entity
        // with no player), and `is_some()` was happy with that — the mutation
        // lane put the fallback back and the test stayed green.
        for (label, found) in [("left", found_left), ("right", found_right)] {
            let Some(found) = found else {
                panic!("the {label} model found no player");
            };
            assert!(
                world
                    .get::<bevy::animation::AnimationPlayer>(found)
                    .is_some(),
                "the {label} answer has to carry a player, got {found:?}"
            );
        }
        assert_ne!(
            found_left, found_right,
            "two models must not share one player: {:?} vs {:?}",
            found_left, found_right
        );
        assert!(
            player_in_subtree(no_player, &children, &players, &roots).is_none(),
            "a subtree with children but no player finds nothing"
        );
        assert!(
            player_in_subtree(bare, &children, &players, &roots).is_none(),
            "an empty subtree finds nothing"
        );
        assert!(
            player_in_subtree(with_nested, &children, &players, &roots).is_some(),
            "a model reaches the player in its own asset"
        );
        assert!(
            player_in_subtree(nested_only, &children, &players, &roots).is_none(),
            "a player behind a nested model's root is not the outer model's"
        );
    }
    #[test]
    fn a_models_turn_lands_on_its_slot() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-rotate-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let turn = [0.0, std::f32::consts::FRAC_PI_2, 0.0];
        let (world, mounted) = mount_config(
            &format!(
                "asset = \"cube.glb\"\nrotate = [{}, {}, {}]",
                turn[0], turn[1], turn[2]
            ),
            &scratch,
        );
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        let node = mounted.nodes["m"];
        let Some(slot) = world.get::<Children>(node).and_then(|children| {
            children
                .iter()
                .find(|child| world.get::<ModelSlot>(**child).is_some())
                .copied()
        }) else {
            panic!("the node has a slot");
        };
        let transform = world
            .get::<Transform>(slot)
            .copied()
            .unwrap_or_else(|| panic!("the slot has a transform"));
        let wanted =
            bevy::math::Quat::from_euler(bevy::math::EulerRot::XYZ, turn[0], turn[1], turn[2]);
        let found = transform.rotation;
        assert!(
            (found.x - wanted.x).abs() < 1e-6
                && (found.y - wanted.y).abs() < 1e-6
                && (found.z - wanted.z).abs() < 1e-6
                && (found.w - wanted.w).abs() < 1e-6,
            "the slot carries the turn: {found:?} vs {wanted:?}"
        );
        // And the node itself is not turned: the envelope places, the model turns.
        let node_transform = world
            .get::<Transform>(node)
            .copied()
            .unwrap_or_else(|| panic!("the node has a transform"));
        assert!(
            (node_transform.rotation.w - 1.0).abs() < 1e-6,
            "the node keeps its own rotation: {:?}",
            node_transform.rotation
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The turn has to arrive through a **refresh** too, not only through a
    /// mount. The review that found the missing test deleted the rotation from
    /// `mount` (caught) and from `refresh` (not caught: the test above never
    /// refreshed with a turn at all), so the two paths are checked separately.
    #[test]
    fn a_turn_that_arrives_through_a_refresh_lands_too() {
        let scratch = std::env::temp_dir().join(format!(
            "midori-model-rotate-refresh-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let (mut world, mount) = mount_model("cube.glb", 1.0, 0.0, &scratch);
        let node = mount.nodes["m"];
        let flat = scene_with("asset = \"cube.glb\"\nscale = 1.0");
        let turned = scene_with(&format!(
            "asset = \"cube.glb\"\nscale = 1.0\nrotate = [0.0, {}, 0.0]",
            std::f32::consts::FRAC_PI_2
        ));
        let answer = refresh(&mut world, node, &flat.nodes[0], &turned.nodes[0]).unwrap();
        assert_eq!(answer, Refreshed::Applied);
        let slot = slot_of(&world, node);
        let found = world.get::<Transform>(slot).copied().unwrap().rotation;
        assert!(
            (found.y - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5,
            "the slot turned: {found:?}"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// A model that says `native = true` keeps the materials the file came
    /// with: the tint is what the plugin draws everything under the node in,
    /// and a native model has none.
    #[test]
    fn a_native_model_is_not_tinted() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-native-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let (plain, mounted) = mount_config("asset = \"cube.glb\"\ncolor = \"#58a6ff\"", &scratch);
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        assert!(
            plain
                .entity(mounted.nodes["m"])
                .get::<ModelTint>()
                .is_some(),
            "a model with a colour is drawn in it"
        );

        let (native, mounted) = mount_config("asset = \"cube.glb\"\nnative = true", &scratch);
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        assert!(
            native
                .entity(mounted.nodes["m"])
                .get::<ModelTint>()
                .is_none(),
            "a native model has no tint to apply"
        );
        // And it is still mounted: `native` changes the paint, not the node.
        assert!(
            native
                .entity(mounted.nodes["m"])
                .get::<Transform>()
                .is_some(),
            "the node keeps its transform"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// A model with `image = "<id>"` becomes a screen for that offscreen
    /// camera — the marker sits on the node, the flat tint does not — and an
    /// id the scene never mounted falls back to the ordinary look.
    #[test]
    fn a_model_naming_an_offscreen_image_becomes_a_screen() {
        use bevy::ecs::world::World;
        let scratch =
            std::env::temp_dir().join(format!("midori-model-screen-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();
        // The scene declares an offscreen camera named `side`: its image
        // handle is in the resource before the model mounts.
        let mut images = midori_plugin::OffscreenImages::default();
        let mut library = bevy::asset::Assets::<bevy::image::Image>::default();
        let handle = library.add(bevy::image::Image::default());
        images.0.insert("side".into(), handle.clone());
        let (world, mounted) = mount_config_with(
            "asset = \"cube.glb\"\ncolor = \"#58a6ff\"\nimage = \"side\"",
            &scratch,
            |world: &mut World| {
                world.insert_resource(images.clone());
            },
        );
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        let node = world.entity(mounted.nodes["m"]);
        let screen = node.get::<ModelScreen>();
        assert!(
            screen.is_some_and(|screen| screen.image == handle),
            "the node carries the offscreen image it named"
        );
        assert!(
            node.get::<ModelTint>().is_none(),
            "a screen is not tinted — the image is the colour"
        );
        // An id the scene does not declare: no screen, and the ordinary look.
        let (world, mounted) = mount_config("asset = \"cube.glb\"\nimage = \"nowhere\"", &scratch);
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        let node = world.entity(mounted.nodes["m"]);
        assert!(
            node.get::<ModelScreen>().is_none(),
            "no such camera, no screen"
        );
        assert!(node.get::<ModelTint>().is_some(), "the flat tint stands in");
        std::fs::remove_dir_all(&scratch).unwrap();
    }
    /// What this checks: mounting never leaves the node holding a transform
    /// built from the scale alone, and the slot it adds instead carries the
    /// scale and *nothing else*.
    ///
    /// The dispatcher writes the scene's `[transform]` *before* the plugin
    /// runs, so a plugin that inserts its own `Transform` replaces it — and
    /// one that does so only after finding an asset server would slip past
    /// this test, which is why `scenes/bench/two.toml` also puts two models
    /// in one picture: overlap is what a still can see and a unit test
    /// cannot.
    ///
    /// The slot is the other half. It used to be spawned only inside
    /// `if let Some(handle)`, so no test could look at it, and a defect
    /// written there — translating the slot instead of scaling it — was
    /// invisible to the unit tests *and* to the two-model still (a slot that
    /// translates still leaves both colours on screen). Now the slot exists
    /// in this world too, and the two assertions below are what a still
    /// cannot make.
    #[test]
    fn a_model_keeps_the_place_the_scene_gives_it() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-mount-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let (world, mount) = mount_model("cube.glb", 2.0, -1.5, &scratch);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let node = mount.nodes["m"];

        // The node keeps the translation the dispatcher set from `[transform]`:
        // a model that replaced it would stack every model on the origin.
        // The sentinel is the point — mount runs in a world with no asset
        // server, and nothing above may return before the line that could
        // replace this.
        let transform = world.entity(node).get::<Transform>().copied();
        assert_eq!(
            transform.map(|transform| transform.translation.x),
            Some(-1.5),
            "the scene's own placement survives the mount"
        );
        assert_eq!(
            transform.map(|transform| transform.scale),
            Some(bevy::math::Vec3::ONE),
            "the node is not scaled: the scale belongs to the model's slot"
        );

        // The colour is recorded whether or not this world can load a model:
        // it is a fact about the document, not about the asset server.
        assert!(
            world.entity(node).get::<ModelTint>().is_some(),
            "a model's tint is part of mounting it"
        );

        // The slot exists in this world as well, so a test can see what it
        // holds: the scale, and no translation. A slot built from
        // `from_translation` — the shape of the defect that hid here — puts
        // a model at twice the distance the scene asked for, and this
        // assertion is red before any rendering happens.
        let children = world
            .entity(node)
            .get::<bevy::ecs::hierarchy::Children>()
            .unwrap_or_else(|| panic!("the model's slot is spawned even with nothing to load"));
        assert_eq!(children.len(), 1, "one slot per model");
        let slot = children[0];
        let slot_transform = world
            .entity(slot)
            .get::<Transform>()
            .copied()
            .unwrap_or_else(|| panic!("the slot carries the model's scale"));
        assert_eq!(
            slot_transform.scale,
            bevy::math::Vec3::splat(2.0),
            "the slot carries the scene's scale"
        );
        assert_eq!(
            slot_transform.translation,
            bevy::math::Vec3::ZERO,
            "the slot must not move the model: the scene's `[transform]` does that"
        );
        // The handle is the only thing this world cannot supply.
        assert!(
            world.entity(slot).get::<WorldAssetRoot>().is_none(),
            "nothing is loaded when nothing can be loaded"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The document names a scene number; the file says how many there are.
    /// Putting those two together is the plugin's job, and it has to happen
    /// while the document is being checked — the loader only finds out after it
    /// has read the model and started a renderer, which is a window and a wait
    /// later than "your document says scene 2 and this file has one scene".
    #[test]
    fn a_scene_past_the_end_is_refused_before_anything_is_drawn() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-scenes-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        // Two scenes, and the file itself nominates the first.
        std::fs::write(
            scratch.join("two.glb"),
            gltf::testing::binary_with(r#"{"nodes":[0]},{"nodes":[]}"#, Some(0)),
        )
        .unwrap();
        std::fs::write(scratch.join("none.gltf"), br#"{"asset":{"version":"2.0"}}"#).unwrap();

        // The last scene exists; one past it does not, and the message says how
        // many there are rather than only that the index was wrong.
        let (_, mount) = mount_config("asset = \"two.glb\"\nscene = 1", &scratch);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let (_, mount) = mount_config("asset = \"two.glb\"\nscene = 2", &scratch);
        assert!(!mount.is_clean(), "scene 2 of 2 must be refused");
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("declares 2 scene(s) (0..=1)"),
            "the refusal counts the scenes: {message}"
        );
        assert!(message.contains("`scene` is 2"), "{message}");

        // A file with no scenes at all is a different sentence: there is no
        // range to name, and `scene = 0` is not a scene either.
        let (_, mount) = mount_config("asset = \"none.gltf\"", &scratch);
        assert!(!mount.is_clean(), "a model with no scenes cannot be shown");
        assert!(
            mount.issues[0].to_string().contains("declares no scenes"),
            "{:?}",
            mount.issues
        );

        // And a file that is not a glTF is named as that, not as a missing
        // scene: the two mistakes look the same to a user and are not.
        std::fs::write(scratch.join("broken.glb"), b"this is not a model").unwrap();
        let (_, mount) = mount_config("asset = \"broken.glb\"", &scratch);
        assert!(!mount.is_clean());
        assert!(
            mount.issues[0]
                .to_string()
                .contains("neither a glTF binary nor glTF JSON"),
            "{:?}",
            mount.issues
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The FILE's own nomination is checked too, whoever asked for it.
    ///
    /// The first version of the scenes check looked only at the document's
    /// `scene` and hard-coded 0 when the document was silent — so a file that
    /// nominated an index it does not have passed `validate` with "0 issues",
    /// reached the loader, and `run` drew a blank frame and exited 0. The
    /// adversarial review found it with a one-scene file saying `scene: 5`.
    #[test]
    fn a_file_that_nominates_a_scene_it_does_not_have_is_refused() {
        let scratch = std::env::temp_dir().join(format!("midori-model-own-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        // One scene; the file itself nominates the fifth.
        std::fs::write(
            scratch.join("bad.glb"),
            gltf::testing::binary_with(r#"{"nodes":[0]}"#, Some(5)),
        )
        .unwrap();
        // The document says nothing about `scene`, so it inherits the file's
        // nomination — and must be told the file is wrong.
        let (_, mount) = mount_config("asset = \"bad.glb\"", &scratch);
        assert!(
            !mount.is_clean(),
            "a file nominating a scene it lacks must be refused"
        );
        let message = mount.issues[0].to_string();
        assert!(
            message.contains("nominates scene 5") && message.contains("declares 1 scene"),
            "{message}"
        );
        // And the document cannot rescue it by naming a valid scene: the file
        // is still malformed, and saying so is the point.
        let (_, mount) = mount_config("asset = \"bad.glb\"\nscene = 0", &scratch);
        assert!(
            !mount.is_clean(),
            "a valid document index does not excuse a malformed file"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// With no `scene` in the document, the file's own nomination decides —
    /// which is what glTF's `scene` field is for.
    #[test]
    fn a_silent_document_shows_the_scene_the_file_nominates() {
        let scratch = std::env::temp_dir().join(format!("midori-model-nom-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            scratch.join("two.glb"),
            gltf::testing::binary_with(r#"{"nodes":[0]},{"nodes":[]}"#, Some(1)),
        )
        .unwrap();
        // Scene 1 is nominated and exists: clean, with no `scene` written.
        let (_, mount) = mount_config("asset = \"two.glb\"", &scratch);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The `.gltf` shape — a JSON document plus its external `.bin` — is a
    /// model file like any other, and the scene check reads it the same way.
    #[test]
    fn a_gltf_json_document_is_a_model_file() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-gltf-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(
            scratch.join("one.gltf"),
            br#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[]}]}"#,
        )
        .unwrap();
        let (world, mount) = mount_config("asset = \"one.gltf\"", &scratch);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        // Nothing to load without an asset server, but the slot is there.
        let node = mount.nodes["m"];
        assert!(world.entity(node).get::<ModelTint>().is_some());
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    #[test]
    fn a_scale_that_is_not_a_size_is_refused_and_a_directory_is_not_a_file() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-scale-{}", std::process::id()));
        std::fs::create_dir_all(scratch.join("dir.glb")).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let mount_with = |config: &str| mount_config(config, &scratch).1;

        // Zero and negative scales are not a size.
        for scale in ["0.0", "-2.0"] {
            let mount = mount_with(&format!("asset = \"cube.glb\"\nscale = {scale}"));
            assert!(!mount.is_clean(), "scale {scale} must be refused");
        }
        // A directory is not a model file.
        let mount = mount_with("asset = \"dir.glb\"");
        assert!(
            mount.issues[0].to_string().contains("which is not a file"),
            "{:?}",
            mount.issues
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }
    // ---- changing a model where it stands ---------------------------------

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("midori-model-refresh-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("cube.glb"), gltf::testing::one_scene()).unwrap();
        std::fs::write(dir.join("other.glb"), gltf::testing::one_scene()).unwrap();
        dir
    }

    fn scene_with(config: &str) -> midori_plugin::SceneDocument {
        midori_plugin::SceneDocument::parse(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n\
             [nodes.transform]\nx = -1.5\n[nodes.config]\n{config}\n"
        ))
        .unwrap()
    }

    /// The slot the plugin spawned under `node`: its own child, marked so.
    fn slot_of(
        world: &bevy::ecs::world::World,
        node: bevy::ecs::entity::Entity,
    ) -> bevy::ecs::entity::Entity {
        world
            .entity(node)
            .get::<Children>()
            .unwrap()
            .iter()
            .find(|child| world.get::<ModelSlot>(**child).is_some())
            .copied()
            .unwrap()
    }

    /// Asks the plugin to change `node`, mounted as `was`, to `now`.
    fn refresh(
        world: &mut bevy::ecs::world::World,
        node: bevy::ecs::entity::Entity,
        was: &midori_plugin::SceneNode,
        now: &midori_plugin::SceneNode,
    ) -> Result<Refreshed, MountError> {
        let mut target = world.get_entity_mut(node).unwrap();
        ModelPlugin::new().refresh(was, now, &mut RefreshCtx::for_entity(&mut target))
    }

    #[test]
    fn a_models_colour_and_size_change_where_it_stands_and_its_asset_does_not() {
        let dir = scratch("in-place");
        let (mut world, mount) = mount_model("cube.glb", 2.0, -1.5, &dir);
        let node = mount.nodes["m"];
        let slot = slot_of(&world, node);
        let shown = scene_with("asset = \"cube.glb\"\ncolor = \"#58a6ff\"\nscale = 2.0\n");

        // Colour and size.
        let recolour = scene_with("asset = \"cube.glb\"\ncolor = \"#3fb950\"\nscale = 3.0\n");
        let answer = refresh(&mut world, node, &shown.nodes[0], &recolour.nodes[0]).unwrap();
        assert_eq!(answer, Refreshed::Applied);
        assert_eq!(world.get::<ModelTint>(node).unwrap().0, hex("#3fb950"));
        // The size is the slot's, and the slot still carries nothing else.
        assert_eq!(
            *world.get::<Transform>(slot).unwrap(),
            Transform::from_scale(bevy::math::Vec3::splat(3.0))
        );
        // The node keeps the place the scene gives it.
        assert_eq!(world.get::<Transform>(node).unwrap().translation.x, -1.5);

        // Which model it is, or which scene of it, cannot change in place.
        let other_asset = scene_with("asset = \"other.glb\"\ncolor = \"#3fb950\"\nscale = 3.0\n");
        let answer = refresh(&mut world, node, &recolour.nodes[0], &other_asset.nodes[0]).unwrap();
        assert_eq!(answer, Refreshed::NeedsMount);
        let other_scene =
            scene_with("asset = \"cube.glb\"\nscene = 0\ncolor = \"#3fb950\"\nscale = 3.0\n");
        let answer = refresh(&mut world, node, &recolour.nodes[0], &other_scene.nodes[0]).unwrap();
        assert_eq!(
            answer,
            Refreshed::NeedsMount,
            "the index was not written before and is now"
        );

        // A size that is not a size is refused, as a mount would refuse it,
        // and nothing of the node has changed when it is.
        let flat = scene_with("asset = \"cube.glb\"\ncolor = \"#3fb950\"\nscale = 0.0\n");
        let refused = refresh(&mut world, node, &recolour.nodes[0], &flat.nodes[0]).unwrap_err();
        assert!(refused.to_string().contains("scale"), "{refused}");
        assert_eq!(
            *world.get::<Transform>(slot).unwrap(),
            Transform::from_scale(bevy::math::Vec3::splat(3.0))
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn refreshing_a_models_colour_repaints_the_meshes_it_already_has() {
        // The tint is what a *mount* leaves; a refresh has to reach the meshes
        // the model already stands with, or the window keeps the old colour
        // until the node is mounted again.
        use bevy::asset::{Assets, Handle};
        use bevy::mesh::Mesh3d;
        use bevy::pbr::MeshMaterial3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<ModelMaterials>();
        let node = world
            .spawn((
                Transform::from_xyz(-1.5, 0.0, 0.0),
                ModelTint(hex("#58a6ff")),
            ))
            .with_children(|node| {
                node.spawn((
                    ModelSlot,
                    Transform::from_scale(bevy::math::Vec3::splat(2.0)),
                ))
                .with_children(|slot| {
                    slot.spawn(Mesh3d(Handle::default()));
                });
            })
            .id();
        let slot = world.entity(node).get::<Children>().unwrap()[0];
        let mesh = world.entity(slot).get::<Children>().unwrap()[0];
        let shown = scene_with("asset = \"cube.glb\"\ncolor = \"#58a6ff\"\nscale = 2.0\n");
        let recolour = scene_with("asset = \"cube.glb\"\ncolor = \"#3fb950\"\nscale = 3.0\n");

        let answer = refresh(&mut world, node, &shown.nodes[0], &recolour.nodes[0]).unwrap();

        assert_eq!(answer, Refreshed::Applied);
        let material = world
            .get::<MeshMaterial3d<StandardMaterial>>(mesh)
            .unwrap_or_else(|| panic!("the mesh was never given a material"))
            .0
            .clone();
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&material)
                .unwrap()
                .base_color,
            hex("#3fb950"),
            "the mesh is drawn in the colour the document now names"
        );
        assert_eq!(
            *world.get::<Transform>(slot).unwrap(),
            Transform::from_scale(bevy::math::Vec3::splat(3.0))
        );
    }

    #[test]
    fn the_meshes_under_a_recoloured_model_are_drawn_in_the_new_colour() {
        use bevy::asset::{Assets, Handle};
        use bevy::mesh::Mesh3d;
        use bevy::pbr::MeshMaterial3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<ModelMaterials>();
        let node = world
            .spawn(ModelTint(hex("#58a6ff")))
            .with_children(|children| {
                children.spawn(ModelSlot).with_children(|mesh| {
                    mesh.spawn(Mesh3d(Handle::default()));
                });
            })
            .id();
        let slot = world.entity(node).get::<Children>().unwrap()[0];
        let mesh = world.entity(slot).get::<Children>().unwrap()[0];
        // A mesh that is nobody's model: not under the node, not touched.
        let bystander = world.spawn(Mesh3d(Handle::default())).id();

        let retinted = retint(&mut world, node, hex("#3fb950"));

        assert_eq!(retinted, 1, "the one mesh under the model, and no other");
        let material = world
            .get::<MeshMaterial3d<StandardMaterial>>(mesh)
            .unwrap()
            .0
            .clone();
        assert_eq!(
            world
                .resource::<Assets<StandardMaterial>>()
                .get(&material)
                .unwrap()
                .base_color,
            hex("#3fb950")
        );
        assert!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(bystander)
                .is_none()
        );
        // A world with no material library has nothing to draw with, and
        // says so rather than failing.
        let mut bare = bevy::ecs::world::World::new();
        let node = bare
            .spawn(ModelTint(hex("#58a6ff")))
            .with_children(|children| {
                children.spawn(Mesh3d(Handle::default()));
            })
            .id();
        assert_eq!(retint(&mut bare, node, hex("#3fb950")), 0);
    }

    fn hex(text: &str) -> bevy::color::Color {
        bevy::color::Srgba::hex(text).unwrap().into()
    }

    /// Whether a colour is a given byte triple, to within rounding.
    fn near_bytes(color: Color, (red, green, blue): (u8, u8, u8)) -> bool {
        let srgba = color.to_srgba();
        (srgba.red * 255.0 - f32::from(red)).abs() < 1e-3
            && (srgba.green * 255.0 - f32::from(green)).abs() < 1e-3
            && (srgba.blue * 255.0 - f32::from(blue)).abs() < 1e-3
    }

    // ---- the wrapper and the rig -------------------------------------------

    /// A scene text with one model at `fixture`, drawn from `config`.
    fn model_scene(fixture: [f32; 3], config: &str) -> midori_plugin::SceneDocument {
        midori_plugin::SceneDocument::parse(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"m\"\nkind = \"model.gltf\"\n\
             [nodes.transform]\nx = {}\ny = {}\nz = {}\n[nodes.config]\n{}\n",
            fixture[0], fixture[1], fixture[2], config
        ))
        .unwrap()
    }

    /// Mounts `model_scene` into a bare world that knows where the files are.
    fn mount_scene(
        fixture: [f32; 3],
        config: &str,
        root: &Path,
    ) -> (bevy::ecs::world::World, midori_plugin::SceneMount) {
        use bevy::ecs::hierarchy::ChildSpawner;
        use midori_plugin::{PluginRegistry, mount_nodes};

        let scene = model_scene(fixture, config);
        let mut registry = PluginRegistry::empty();
        registry.register(ModelPlugin::new()).unwrap();
        let mut world = bevy::ecs::world::World::new();
        world.insert_resource(midori_plugin::SceneAssets::new(root));
        let root_entity = world.spawn_empty().id();
        let mount = {
            let mut spawner = ChildSpawner::new(&mut world, root_entity);
            mount_nodes(&mut spawner, &scene.nodes, &registry)
        };
        (world, mount)
    }

    /// Where a point of the model's own geometry lands, by walking the
    /// transforms the mount actually built.
    fn lands_at(world: &bevy::ecs::world::World, node: Entity, point: Vec3) -> Vec3 {
        let mut matrix = world.get::<Transform>(node).unwrap().to_matrix();
        let slot = slot_of(world, node);
        matrix *= world.get::<Transform>(slot).unwrap().to_matrix();
        if let Some(rig) = world.get::<Children>(slot).and_then(|c| c.first()).copied() {
            matrix *= world.get::<Transform>(rig).unwrap().to_matrix();
        }
        matrix.transform_point3(point)
    }

    /// chest places a model as a wrapper at the fixture with the parsed rig
    /// shifted by the negative of it: `rotate · scale · (p − fixture) + fixture`.
    /// `offset` is that shift, and the node/slot/rig the plugin builds must
    /// compose to the same place — with a turn and a scale, so that getting
    /// the order wrong (the offset scaled, or the turn applied to the
    /// fixture) shows.
    #[test]
    fn an_offset_is_chests_rig_inside_the_wrapper() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-offset-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let fixture = [10.0, 2.0, -7.0];
        let config = format!(
            "asset = \"cube.glb\"\nscale = 2.0\nrotate = [0.0, {}, 0.0]\noffset = [{}, {}, {}]\nmaterial = \"machine\"",
            std::f32::consts::FRAC_PI_2,
            -fixture[0],
            -fixture[1],
            -fixture[2]
        );
        let (world, mounted) = mount_scene(fixture, &config, &scratch);
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        let node = mounted.nodes["m"];
        let slot = slot_of(&world, node);
        let rig = world.get::<Children>(slot).and_then(|c| c.first()).copied();
        let rig = rig.unwrap_or_else(|| panic!("an offset puts the asset on a rig"));

        // The wrapper stands at the fixture, and carries the turn and scale.
        let node_transform = *world.get::<Transform>(node).unwrap();
        assert_eq!(node_transform.translation, Vec3::from_array(fixture));
        let slot_transform = *world.get::<Transform>(slot).unwrap();
        assert_eq!(
            slot_transform.translation,
            Vec3::ZERO,
            "the slot never moves the model"
        );
        assert_eq!(slot_transform.scale, Vec3::splat(2.0));
        // The rig carries the offset and nothing else.
        let rig_transform = *world.get::<Transform>(rig).unwrap();
        assert_eq!(rig_transform.scale, Vec3::ONE);
        assert!((rig_transform.rotation.w - 1.0).abs() < 1e-6);
        assert_eq!(
            rig_transform.translation,
            Vec3::new(-fixture[0], -fixture[1], -fixture[2]),
            "the rig is shifted by the offset as written"
        );

        // And a point of geometry lands where chest's wrapper/rig pair puts
        // it: R · (s·p − s·fixture) + fixture.
        let point = Vec3::new(1.0, 1.0, 1.0);
        let turn = bevy::math::Quat::from_rotation_y(std::f32::consts::FRAC_PI_2);
        let fixture = Vec3::from_array(fixture);
        let chests = turn * (2.0 * point - 2.0 * fixture) + fixture;
        let ours = lands_at(&world, node, point);
        assert!((ours - chests).length() < 1e-4, "{ours:?} vs {chests:?}");
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// No offset, or an offset of zero, is the shape every model had before:
    /// the asset on the slot, and nothing under the slot.
    #[test]
    fn a_zero_offset_leaves_the_asset_on_the_slot() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-zero-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        for config in [
            "asset = \"cube.glb\"".to_owned(),
            "asset = \"cube.glb\"\noffset = [0.0, 0.0, 0.0]\n".to_owned(),
            "asset = \"cube.glb\"\noffset = [-0.0, 0.0, 0.0]\n".to_owned(),
        ] {
            let (world, mounted) = mount_scene([3.0, 0.0, 4.0], &config, &scratch);
            assert!(mounted.is_clean(), "{:?}", mounted.issues);
            let slot = slot_of(&world, mounted.nodes["m"]);
            assert!(
                world.get::<Children>(slot).is_none(),
                "no rig without an offset: {config:?}"
            );
            assert!(world.get::<ModelRig>(slot).is_none());
        }
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    // ---- surfaces -----------------------------------------------------------

    /// The accent is read as the board reads its theme: the written channels,
    /// linear. `#4091ff` is the theme's `64 145 255`, which three.js is handed
    /// as (0.251, 0.569, 1.0) — never its sRGB decode.
    #[test]
    fn the_accent_is_read_as_linear_not_decoded() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-accent-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();
        let (world, mounted) = mount_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"\naccent = \"#4091ff\"",
            &scratch,
        );
        assert!(mounted.is_clean(), "{:?}", mounted.issues);
        let dressed = world
            .get::<ModelSurface>(mounted.nodes["m"])
            .unwrap()
            .dressed();
        assert_eq!(dressed.surface, Surface::Machine);
        assert_eq!(
            dressed.accent(),
            LinearRgba::new(64.0 / 255.0, 145.0 / 255.0, 1.0, 1.0)
        );
        let decoded = Color::srgb(64.0 / 255.0, 145.0 / 255.0, 1.0).to_linear();
        assert!(
            decoded.red < 0.06,
            "the sRGB decode is a different, darker colour: {decoded:?}"
        );
        assert_ne!(dressed.accent(), decoded);
        // The node wears the role and not a tint.
        assert!(world.get::<ModelTint>(mounted.nodes["m"]).is_none());
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// Every way of naming two looks at once, or asking a role for what it
    /// cannot use, is refused — and the message names the key.
    #[test]
    fn two_looks_at_once_are_refused_by_name() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-looks-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();
        let cases = [
            (
                "asset = \"cube.glb\"\ncolor = \"#fff\"\nmaterial = \"machine\"",
                "`color` and `material`",
            ),
            (
                "asset = \"cube.glb\"\nnative = true\nmaterial = \"shell\"",
                "`native` and `material`",
            ),
            (
                "asset = \"cube.glb\"\nmaterial = \"native\"\naccent = \"#fff\"",
                "`accent` tints a material role",
            ),
            (
                "asset = \"cube.glb\"\naccent = \"#fff\"",
                "`accent` tints a material role",
            ),
            (
                "asset = \"cube.glb\"\nmaterial = \"machine\"\ntime_scale = 2.0",
                "`time_scale` moves a `holographic`",
            ),
            (
                "asset = \"cube.glb\"\nmaterial = \"holographic\"\ntime_scale = -1.0",
                "`time_scale` must be zero or a positive",
            ),
            (
                "asset = \"cube.glb\"\noffset = [0.0, nan, 0.0]",
                "`offset` must be three finite numbers",
            ),
        ];
        for (config, named) in cases {
            let (_, mounted) = mount_scene([0.0; 3], config, &scratch);
            assert!(!mounted.is_clean(), "{config:?} must be refused");
            let message = mounted.issues[0].to_string();
            assert!(message.contains(named), "{config:?}: {message}");
        }
        // And the same refusals through a refresh.
        let (mut world, mounted) = mount_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"",
            &scratch,
        );
        let node = mounted.nodes["m"];
        let shown = model_scene([0.0; 3], "asset = \"cube.glb\"\nmaterial = \"machine\"");
        let both = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"\ncolor = \"#fff\"",
        );
        let refused = refresh(&mut world, node, &shown.nodes[0], &both.nodes[0]).unwrap_err();
        assert!(
            refused.to_string().contains("`color` and `material`"),
            "{refused}"
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// A bare world with the two material libraries and one model node whose
    /// mesh is `levels` below it, wearing `dressed`.
    fn dressed_world(dressed: Dressed, levels: usize) -> (bevy::ecs::world::World, Entity, Entity) {
        use bevy::asset::{Assets, Handle};
        use bevy::mesh::Mesh3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<HolographicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let node = world.spawn(ModelSurface(dressed)).id();
        let mut parent = node;
        for _ in 0..levels {
            let child = world.spawn_empty().id();
            world.entity_mut(parent).add_child(child);
            parent = child;
        }
        let mesh = world.spawn(Mesh3d(Handle::default())).id();
        world.entity_mut(parent).add_child(mesh);
        (world, node, mesh)
    }

    /// The embedded-light re-aiming, measured against the shape bevy_gltf
    /// actually spawns: the glTF node's transform on a PARENT entity, the
    /// light itself at the origin under it. A light rooted under a
    /// `WorldAssetRoot` takes the turn that points it from the parent's
    /// position at the origin; a scene-document light (no such root) and a
    /// light whose parent sits at the origin are both left untouched.
    #[test]
    fn embedded_directionals_aim_from_their_node() {
        use bevy::asset::Handle;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::light::DirectionalLight;
        use bevy::transform::prelude::Transform;

        let mut world = bevy::ecs::world::World::new();
        let root = world.spawn(WorldAssetRoot(Handle::default())).id();
        // embedded: node parent at (1, 1, 1), light at the origin beneath it
        let node = world
            .spawn(Transform::from_translation(bevy::math::Vec3::new(
                1.0, 1.0, 1.0,
            )))
            .id();
        world.entity_mut(root).add_child(node);
        let embedded = world.spawn(DirectionalLight::default()).id();
        world.entity_mut(node).add_child(embedded);
        // embedded but at the origin: no direction to name
        let origin_node = world.spawn(Transform::default()).id();
        world.entity_mut(root).add_child(origin_node);
        let at_origin = world.spawn(DirectionalLight::default()).id();
        world.entity_mut(origin_node).add_child(at_origin);
        // a scene-document light: not under any WorldAssetRoot
        let document = world
            .spawn((
                Transform::from_translation(bevy::math::Vec3::new(0.0, 5.0, 0.0)),
                DirectionalLight::default(),
            ))
            .id();

        world.run_system_once(aim_embedded_directionals).unwrap();
        world.run_system_once(aim_embedded_directionals).unwrap(); // Added only fires once

        let aim = world.entity(embedded).get::<Transform>().unwrap().rotation;
        let expected = Transform::from_translation(bevy::math::Vec3::new(1.0, 1.0, 1.0))
            .looking_at(bevy::math::Vec3::ZERO, bevy::math::Vec3::Y)
            .rotation;
        assert!(
            aim.abs_diff_eq(expected, 1e-5),
            "the embedded light turns to its node: {aim:?} vs {expected:?}"
        );
        // bevy_light requires a Transform on a light, so "untouched" reads as
        // "still the identity turn", not "no Transform at all".
        let untouched = world
            .entity(at_origin)
            .get::<Transform>()
            .map(|t| t.rotation);
        assert!(
            untouched.is_none_or(|q| q == bevy::math::Quat::IDENTITY),
            "a light whose node is at the origin keeps its turn"
        );
        let document_aim = world.entity(document).get::<Transform>().unwrap();
        assert_eq!(
            document_aim.rotation,
            bevy::math::Quat::IDENTITY,
            "a scene-document light is not turned"
        );
    }

    /// The board's dark roles, as measured on its running scene: machinery is
    /// gunmetal with a faint accent glow, a shell is the translucent housing
    /// the machinery shows through, and the ghost is the additive surface.
    #[test]
    fn the_roles_are_the_boards_materials() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::light::NotShadowCaster;
        use bevy::material::AlphaMode;

        let accent = LinearRgba::new(64.0 / 255.0, 145.0 / 255.0, 1.0, 1.0);

        // Machinery: found through the slot and the rig, two levels down.
        let (mut world, _, mesh) = dressed_world(Dressed::new(Surface::Machine, accent, 0.0), 2);
        world.run_system_once(dress_new_meshes).unwrap();
        let solid = world.resource::<Assets<StandardMaterial>>();
        let material = solid
            .get(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                    .unwrap()
                    .0,
            )
            .unwrap();
        assert_eq!(material.metallic, 0.88);
        assert_eq!(material.perceptual_roughness, 0.35);
        assert_eq!(material.clearcoat, 0.5);
        assert!(
            near_bytes(material.base_color, (0x4a, 0x5a, 0x6a)),
            "{:?}",
            material.base_color.to_srgba()
        );
        assert_eq!(
            material.emissive,
            accent * 0.04,
            "the glow is the accent, as linear, times 0.04"
        );
        assert!(
            world.get::<NotShadowCaster>(mesh).is_none(),
            "machinery casts its shadow"
        );

        // A shell: the same paint family, translucent, both faces, no shadow.
        let (mut world, _, mesh) = dressed_world(Dressed::new(Surface::Shell, accent, 0.0), 1);
        world.run_system_once(dress_new_meshes).unwrap();
        let solid = world.resource::<Assets<StandardMaterial>>();
        let material = solid
            .get(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                    .unwrap()
                    .0,
            )
            .unwrap();
        assert_eq!(material.metallic, 0.3);
        assert_eq!(material.alpha_mode, AlphaMode::Blend);
        assert!(material.double_sided);
        assert!(
            (material.base_color.to_srgba().alpha - 0.275).abs() < 1e-6,
            "opacity 0.275"
        );
        assert!(
            near_bytes(material.base_color, (0x3a, 0x4a, 0x5a)),
            "{:?}",
            material.base_color.to_srgba()
        );
        assert_eq!(
            material.emissive,
            LinearRgba::BLACK,
            "a shell does not glow"
        );
        assert!(
            world.get::<NotShadowCaster>(mesh).is_some(),
            "a housing never casts a solid shadow"
        );

        // The ghost: an additive holographic material, with the accent's
        // derivations in its binding and its clock rate kept.
        let (mut world, _, mesh) =
            dressed_world(Dressed::new(Surface::Holographic, accent, 0.5), 3);
        world.run_system_once(dress_new_meshes).unwrap();
        let ghosts = world.resource::<Assets<HolographicMaterial>>();
        let ghost = ghosts
            .get(
                &world
                    .get::<MeshMaterial3d<HolographicMaterial>>(mesh)
                    .unwrap()
                    .0,
            )
            .unwrap();
        assert_eq!(ghost.edge_color(), accent);
        assert_eq!(
            ghost.parameters(),
            bevy::math::Vec4::new(0.0, 0.05, 0.85, 1.0)
        );
        let mut half = ghost.clone();
        half.set_seconds(2.0);
        assert_eq!(half.shown_time(), 1.0, "half speed");
        assert!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                .is_none()
        );
    }

    /// One role, one accent and one rate share one material: two meshes
    /// dressed the same way hold the same handle, and a different accent or
    /// rate holds another.
    #[test]
    fn a_role_shares_its_material_and_keeps_itself_apart() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<HolographicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let accent = LinearRgba::new(0.2, 0.5, 1.0, 1.0);
        let looks = [
            Dressed::new(Surface::Holographic, accent, 1.0),
            Dressed::new(Surface::Holographic, accent, 1.0),
            Dressed::new(Surface::Holographic, accent, 0.5),
            Dressed::new(Surface::Holographic, accent * 2.0, 1.0),
            Dressed::new(Surface::Machine, accent, 0.0),
            Dressed::new(Surface::Machine, accent, 0.0),
            Dressed::new(Surface::Machine, accent, 9.0),
        ];
        let meshes: Vec<Entity> = looks
            .iter()
            .map(|dressed| {
                let model = world.spawn(ModelSurface(*dressed)).id();
                let mesh = world.spawn(Mesh3d(bevy::asset::Handle::default())).id();
                world.entity_mut(model).add_child(mesh);
                mesh
            })
            .collect();
        world.run_system_once(dress_new_meshes).unwrap();
        let ghost = |mesh: Entity| {
            world
                .get::<MeshMaterial3d<HolographicMaterial>>(mesh)
                .unwrap()
                .0
                .id()
        };
        let solid = |mesh: Entity| {
            world
                .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                .unwrap()
                .0
                .id()
        };
        assert_eq!(
            ghost(meshes[0]),
            ghost(meshes[1]),
            "same role, accent and rate: one material"
        );
        assert_ne!(
            ghost(meshes[0]),
            ghost(meshes[2]),
            "a different rate is a different ghost"
        );
        assert_ne!(
            ghost(meshes[0]),
            ghost(meshes[3]),
            "a different accent is a different ghost"
        );
        assert_eq!(
            solid(meshes[4]),
            solid(meshes[5]),
            "same role and accent: one material"
        );
        // A solid role ignores the clock rate: it is not part of what it is.
        assert_eq!(
            solid(meshes[4]),
            solid(meshes[6]),
            "a solid role has no clock rate"
        );
    }

    /// The ghost follows the scene's clock: the system moves it to wherever
    /// the clock stands, and leaves a material already there untouched.
    #[test]
    fn the_ghost_follows_the_scene_clock() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;

        let mut world = dressed_world(
            Dressed::new(
                Surface::Holographic,
                LinearRgba::new(0.2, 0.5, 1.0, 1.0),
                1.0,
            ),
            1,
        )
        .0;
        world.run_system_once(dress_new_meshes).unwrap();
        let (id, _) = world
            .resource::<Assets<HolographicMaterial>>()
            .iter()
            .next()
            .unwrap();
        assert_eq!(
            world
                .resource::<Assets<HolographicMaterial>>()
                .get(id)
                .unwrap()
                .seconds(),
            0.0
        );

        world.insert_resource(SceneClock::at(2.5));
        world.run_system_once(advance_ghosts).unwrap();
        let ghosts = world.resource::<Assets<HolographicMaterial>>();
        assert_eq!(ghosts.get(id).unwrap().seconds(), 2.5);
        assert_eq!(ghosts.get(id).unwrap().shown_time(), 2.5);

        // A pinned clock costs nothing: the material is not modified again.
        world.run_system_once(advance_ghosts).unwrap();
        assert_eq!(
            world
                .resource::<Assets<HolographicMaterial>>()
                .get(id)
                .unwrap()
                .seconds(),
            2.5
        );

        // No clock, no motion: a world without one leaves the ghost alone.
        let mut bare = dressed_world(
            Dressed::new(
                Surface::Holographic,
                LinearRgba::new(0.2, 0.5, 1.0, 1.0),
                1.0,
            ),
            1,
        )
        .0;
        bare.run_system_once(dress_new_meshes).unwrap();
        bare.run_system_once(advance_ghosts).unwrap();
        let (_, ghost) = bare
            .resource::<Assets<HolographicMaterial>>()
            .iter()
            .next()
            .unwrap();
        assert_eq!(ghost.seconds(), 0.0);
    }

    /// What a refresh may change where the model stands: the accent (the
    /// meshes are re-dressed), the clock rate, the scale — and what it may
    /// not: the offset and the role are a mount again.
    #[test]
    fn a_refresh_redresses_in_place_and_mounts_structural_changes() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-redress-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();
        use bevy::asset::Assets;
        use bevy::mesh::Mesh3d;

        let first =
            "asset = \"cube.glb\"\nmaterial = \"machine\"\naccent = \"#4091ff\"\nscale = 1.0";
        let (mut world, mounted) = mount_scene([0.0; 3], first, &scratch);
        let node = mounted.nodes["m"];
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<ModelMaterials>();
        // One mesh under the node, as the loader would have spawned it.
        let slot = slot_of(&world, node);
        let mesh = world.spawn(Mesh3d(bevy::asset::Handle::default())).id();
        world.entity_mut(slot).add_child(mesh);

        // The accent changes: the mesh wears the new glow.
        let recoloured = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"\naccent = \"#ff0000\"\nscale = 1.0",
        );
        assert_eq!(
            refresh(
                &mut world,
                node,
                &model_scene([0.0; 3], first).nodes[0],
                &recoloured.nodes[0]
            )
            .unwrap(),
            Refreshed::Applied
        );
        let solid = world.resource::<Assets<StandardMaterial>>();
        let material = solid
            .get(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                    .unwrap()
                    .0,
            )
            .unwrap();
        assert_eq!(
            material.emissive,
            LinearRgba::new(1.0, 0.0, 0.0, 1.0) * 0.04
        );

        // The offset and the role are structural.
        let moved = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"\naccent = \"#ff0000\"\nscale = 1.0\noffset = [1.0, 0.0, 0.0]",
        );
        assert_eq!(
            refresh(&mut world, node, &recoloured.nodes[0], &moved.nodes[0]).unwrap(),
            Refreshed::NeedsMount
        );
        // One role for another is put on where the model stands: the mesh
        // is re-dressed, and picks up the housing's no-shadow mark.
        let shelled = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"shell\"\nscale = 1.0",
        );
        assert_eq!(
            refresh(&mut world, node, &recoloured.nodes[0], &shelled.nodes[0]).unwrap(),
            Refreshed::Applied
        );
        let solid = world.resource::<Assets<StandardMaterial>>();
        let material = solid
            .get(
                &world
                    .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                    .unwrap()
                    .0,
            )
            .unwrap();
        assert_eq!(material.alpha_mode, bevy::material::AlphaMode::Blend);
        assert!(world.get::<bevy::light::NotShadowCaster>(mesh).is_some());
        // A housing that becomes machinery casts again.
        let machine = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"machine\"\nscale = 1.0",
        );
        assert_eq!(
            refresh(&mut world, node, &shelled.nodes[0], &machine.nodes[0]).unwrap(),
            Refreshed::Applied
        );
        assert!(world.get::<bevy::light::NotShadowCaster>(mesh).is_none());
        // Back to the file's own materials: those were replaced, so the file
        // has to be read again.
        let native = model_scene(
            [0.0; 3],
            "asset = \"cube.glb\"\nmaterial = \"native\"\nscale = 1.0",
        );
        assert_eq!(
            refresh(&mut world, node, &machine.nodes[0], &native.nodes[0]).unwrap(),
            Refreshed::NeedsMount
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }

    /// The plugin builds into an application that has no asset server — the
    /// bare app the serving tests run — without asking one for a material.
    /// (It used to: `MaterialPlugin` needs the server, and twenty-nine tests
    /// that never load an asset panicked on it.)
    #[test]
    fn the_plugin_builds_where_no_asset_can_be_loaded() {
        let mut app = bevy::app::App::new();
        ModelPlugin::new().build(&mut app);
        assert!(app.world().contains_resource::<ModelMaterials>());
        assert!(app.world().get_resource::<AssetServer>().is_none());
    }

    /// A `StandardMaterial` that `from_standard` accepts, built
    /// from the defaults with only the conversion-relevant fields set.
    fn convertible(texture: bevy::asset::Handle<bevy::image::Image>) -> StandardMaterial {
        StandardMaterial {
            base_color: Color::srgb(0.5, 0.25, 0.125),
            base_color_texture: Some(texture),
            unlit: true,
            ..Default::default()
        }
    }

    #[test]
    fn only_unlit_textured_opaque_native_meshes_take_the_basic_path() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<BasicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let texture = bevy::asset::Handle::<bevy::image::Image>::default();
        let unlit = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(convertible(texture.clone()));
        let mesh = world.spawn((Mesh3d::default(), MeshMaterial3d(unlit))).id();
        world.run_system_once(dress_new_meshes).unwrap();
        let basic_handle = world
            .get::<MeshMaterial3d<BasicMaterial>>(mesh)
            .cloned()
            .unwrap_or_else(|| panic!("an unlit opaque textured mesh takes the basic path"));
        let basic = world
            .resource::<Assets<BasicMaterial>>()
            .get(&basic_handle.0)
            .unwrap();
        assert_eq!(basic.base_color_texture, texture);
        assert_eq!(
            basic.base_color(),
            LinearRgba::from(Color::srgb(0.5, 0.25, 0.125))
        );
        assert_eq!(
            basic.mode(),
            basic::UNLIT,
            "an unlit conversion takes the unlit mode, not the Lambert one"
        );
        assert_eq!(
            <BasicMaterial as bevy::pbr::Material>::alpha_mode(basic),
            bevy::material::AlphaMode::Opaque
        );
        assert!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(mesh)
                .is_some(),
            "the source material remains available for comparison"
        );
    }

    /// Each thing `basic.wesl` does not do, as a material that relies on it:
    /// every one of these must stay on `StandardMaterial`. The PBR shader's
    /// unlit path discards, premultiplies and transforms; the shortcut must
    /// never be taken for a material that needs any of that.
    #[test]
    fn every_unimplemented_visible_property_keeps_the_standard_material() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let texture = bevy::asset::Handle::<bevy::image::Image>::default();
        let cases: Vec<(&str, StandardMaterial)> = vec![
            ("no texture", StandardMaterial::default()),
            (
                "lit",
                StandardMaterial {
                    base_color_texture: Some(texture.clone()),
                    unlit: false,
                    ..Default::default()
                },
            ),
            (
                "alpha mask",
                StandardMaterial {
                    alpha_mode: bevy::material::AlphaMode::Mask(0.5),
                    ..convertible(texture.clone())
                },
            ),
            // "alpha blend" is ACCEPTED since round 80: the shader writes
            // base_color.a * texel.a for every mode, so a BLEND material
            // passes its alpha through and the pipeline blends it.
            (
                "alpha add",
                StandardMaterial {
                    alpha_mode: bevy::material::AlphaMode::Add,
                    ..convertible(texture.clone())
                },
            ),
            (
                "uv channel 1",
                StandardMaterial {
                    base_color_channel: bevy::mesh::UvChannel::Uv1,
                    ..convertible(texture.clone())
                },
            ),
            (
                "uv transform",
                StandardMaterial {
                    uv_transform: bevy::math::Affine2::from_scale(bevy::math::Vec2::splat(2.0)),
                    ..convertible(texture.clone())
                },
            ),
            // "depth bias" is CARRIED since round 104: BasicMaterial exposes
            // Material::depth_bias, so the pass applies the source's bias.
            (
                "parallax depth map",
                StandardMaterial {
                    depth_map: Some(texture.clone()),
                    ..convertible(texture.clone())
                },
            ),
            (
                "switches the cull off without being double-sided",
                StandardMaterial {
                    cull_mode: None,
                    double_sided: false,
                    ..convertible(texture.clone())
                },
            ),
            (
                "culls the front (negatively scaled glTF node)",
                StandardMaterial {
                    cull_mode: Some(bevy::render::render_resource::Face::Front),
                    ..convertible(texture.clone())
                },
            ),
        ];
        assert!(
            cases
                .iter()
                .all(|(_, material)| BasicMaterial::from_standard(material, 0.0).is_none()),
            "from_standard must refuse every case this test lists"
        );
        // A double-sided source is the one cull-state exception (round 49): the
        // material carries the flag, the pipeline stops culling, and the shader
        // flips the normal on back faces — exactly what the PBR shader does.
        assert!(
            BasicMaterial::from_standard(
                &StandardMaterial {
                    cull_mode: None,
                    double_sided: true,
                    ..convertible(texture.clone())
                },
                0.0
            )
            .is_some_and(|made| made.double_sided),
            "a double-sided source converts and carries the flag the pipeline specialises on"
        );
        assert!(
            BasicMaterial::from_standard(&convertible(texture.clone()), 0.0)
                .is_some_and(|made| !made.double_sided),
            "and a back-culled source converts and stays single-sided"
        );

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<BasicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let meshes: Vec<(&str, Entity)> = cases
            .into_iter()
            .map(|(name, material)| {
                let handle = world
                    .resource_mut::<Assets<StandardMaterial>>()
                    .add(material);
                (
                    name,
                    world
                        .spawn((Mesh3d::default(), MeshMaterial3d(handle)))
                        .id(),
                )
            })
            .collect();
        world.run_system_once(dress_new_meshes).unwrap();
        for (name, mesh) in meshes {
            assert!(
                world.get::<MeshMaterial3d<BasicMaterial>>(mesh).is_none(),
                "`{name}` must stay on StandardMaterial"
            );
        }
    }

    /// A lightmap is a mesh property, not a material one: with a Lightmap on
    /// any mesh the shortcut is refused even for a material that otherwise
    /// qualifies, because the PBR shader samples the lightmap after its
    /// unlit gate and `basic.wesl` never does.
    #[test]
    fn a_lightmapped_scene_keeps_even_a_convertible_material_on_the_standard_path() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<BasicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let texture = bevy::asset::Handle::<bevy::image::Image>::default();
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(convertible(texture));
        let mesh = world
            .spawn((Mesh3d::default(), MeshMaterial3d(material)))
            .id();
        world.spawn(bevy::pbr::Lightmap::default());
        world.run_system_once(dress_new_meshes).unwrap();
        assert!(
            world.get::<MeshMaterial3d<BasicMaterial>>(mesh).is_none(),
            "a lightmapped scene must not take the unlit-textured shortcut"
        );
    }

    /// Fog is a scene property, not a material one: with a DistanceFog on any
    /// camera the shortcut is refused even for a material that otherwise
    /// qualifies, because `basic.wesl` applies no fog.
    #[test]
    fn a_fogged_scene_keeps_even_a_convertible_material_on_the_standard_path() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<Assets<BasicMaterial>>();
        world.init_resource::<ModelMaterials>();
        let texture = bevy::asset::Handle::<bevy::image::Image>::default();
        let material = world
            .resource_mut::<Assets<StandardMaterial>>()
            .add(convertible(texture));
        let mesh = world
            .spawn((Mesh3d::default(), MeshMaterial3d(material)))
            .id();
        world.spawn(bevy::pbr::DistanceFog::default());
        world.run_system_once(dress_new_meshes).unwrap();
        assert!(
            world.get::<MeshMaterial3d<BasicMaterial>>(mesh).is_none(),
            "a fogged scene must not take the unfogged shortcut"
        );
    }

    /// A world with Bevy's material library but not the ghost's — the shape
    /// the windowed application had before its platform plugins were ordered
    /// first — still dresses a flat tint and a solid role, and skips only the
    /// look whose library is missing. (A single guard for both libraries
    /// returned before the loop and left every flat model undressed; the
    /// windowed still lane caught it as a corridor of white boxes.)
    #[test]
    fn each_look_takes_only_the_library_it_needs() {
        use bevy::asset::Assets;
        use bevy::ecs::system::RunSystemOnce;
        use bevy::mesh::Mesh3d;

        let accent = LinearRgba::new(0.2, 0.5, 1.0, 1.0);
        let mut world = bevy::ecs::world::World::new();
        world.init_resource::<Assets<StandardMaterial>>();
        world.init_resource::<ModelMaterials>();
        let looks = [
            Inherited::Tint(hex("#58a6ff")),
            Inherited::Role(Dressed::new(Surface::Machine, accent, 0.0)),
            Inherited::Role(Dressed::new(Surface::Holographic, accent, 1.0)),
        ];
        let meshes: Vec<Entity> = looks
            .iter()
            .map(|look| {
                let model = match look {
                    Inherited::Tint(color) => world.spawn(ModelTint(*color)).id(),
                    Inherited::Role(dressed) => world.spawn(ModelSurface(*dressed)).id(),
                    Inherited::Screen(image, _, _, _) => world
                        .spawn(ModelScreen {
                            image: image.clone(),
                            of_main: false,
                            layer: 0,
                            post: None,
                        })
                        .id(),
                };
                let mesh = world.spawn(Mesh3d(bevy::asset::Handle::default())).id();
                world.entity_mut(model).add_child(mesh);
                mesh
            })
            .collect();
        world.run_system_once(dress_new_meshes).unwrap();
        assert!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(meshes[0])
                .is_some(),
            "a flat tint needs only the standard library"
        );
        assert!(
            world
                .get::<MeshMaterial3d<StandardMaterial>>(meshes[1])
                .is_some(),
            "a solid role needs only the standard library"
        );
        assert!(
            world
                .get::<MeshMaterial3d<HolographicMaterial>>(meshes[2])
                .is_none(),
            "with no library to make it in, the ghost is skipped — and only it"
        );
        // With the ghost's library there too, the ghost is dressed as well.
        world.init_resource::<Assets<HolographicMaterial>>();
        let model = world
            .spawn(ModelSurface(Dressed::new(
                Surface::Holographic,
                accent,
                1.0,
            )))
            .id();
        let mesh = world.spawn(Mesh3d(bevy::asset::Handle::default())).id();
        world.entity_mut(model).add_child(mesh);
        world.run_system_once(dress_new_meshes).unwrap();
        assert!(
            world
                .get::<MeshMaterial3d<HolographicMaterial>>(mesh)
                .is_some()
        );
    }

    /// A node wears one look: going from a flat tint to a role replaces it,
    /// and so does going back.
    #[test]
    fn a_node_wears_one_look_at_a_time() {
        let scratch =
            std::env::temp_dir().join(format!("midori-model-onelook-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(scratch.join("cube.glb"), gltf::testing::one_scene()).unwrap();

        let flat = "asset = \"cube.glb\"\ncolor = \"#58a6ff\"\nscale = 1.0";
        let machine = "asset = \"cube.glb\"\nmaterial = \"machine\"\nscale = 1.0";
        let native = "asset = \"cube.glb\"\nmaterial = \"native\"\nscale = 1.0";
        let (mut world, mounted) = mount_scene([0.0; 3], flat, &scratch);
        let node = mounted.nodes["m"];
        assert!(
            world.get::<ModelTint>(node).is_some() && world.get::<ModelSurface>(node).is_none()
        );

        let flat_scene = model_scene([0.0; 3], flat);
        assert_eq!(
            refresh(
                &mut world,
                node,
                &flat_scene.nodes[0],
                &model_scene([0.0; 3], machine).nodes[0]
            )
            .unwrap(),
            Refreshed::Applied
        );
        assert!(
            world.get::<ModelTint>(node).is_none() && world.get::<ModelSurface>(node).is_some()
        );
        // A role that stays a role is re-dressed, not mounted.
        assert_eq!(
            refresh(
                &mut world,
                node,
                &model_scene([0.0; 3], machine).nodes[0],
                &model_scene([0.0; 3], native).nodes[0]
            )
            .unwrap(),
            Refreshed::NeedsMount
        );
        std::fs::remove_dir_all(&scratch).unwrap();
    }
}

#[cfg(test)]
mod mip_tests {
    use super::mip_chain;

    #[test]
    fn a_4x4_image_gets_three_tightly_packed_levels() -> Result<(), String> {
        // 4x4 RGBA: 16 pixels, each a distinct grey so every average is
        // checkable by hand.
        let mut top = Vec::new();
        for i in 0..16u8 {
            top.extend_from_slice(&[i * 16, i * 16, i * 16, 255]);
        }
        let (chain, levels) = mip_chain(&top, 4, 4);
        if levels != 3 {
            return Err(format!("4x4 has three levels (4, 2, 1), got {levels}"));
        }
        if chain.len() != (16 + 4 + 1) * 4 {
            return Err(format!(
                "tightly packed mip-major is 84 bytes, got {}",
                chain.len()
            ));
        }
        if chain[..64] != top[..] {
            return Err("level 0 is the input".into());
        }
        // level 1 pixel (0,0) averages input pixels 0, 1, 4, 5 -> greys 0, 16, 64, 80 -> mean 40.
        let l1 = &chain[64..80];
        if l1[0] != 40 || l1[1] != 40 || l1[2] != 40 || l1[3] != 255 {
            return Err(format!(
                "level 1 (0,0) is the 2x2 box average 40, got {l1:?}"
            ));
        }
        // level 2 is the mean of everything: greys 0..240 -> 120.
        let l2 = &chain[80..84];
        if l2[0] != 120 || l2[3] != 255 {
            return Err(format!("level 2 is the mean grey 120, got {l2:?}"));
        }
        Ok(())
    }

    #[test]
    fn an_odd_sided_image_averages_what_it_has_and_stops_at_wgpu_cap() -> Result<(), String> {
        // 3x1: one halving to 2x1, then 1x1; wgpu caps a 3-wide texture at 2 levels.
        let top: Vec<u8> = (0..3u8).flat_map(|i| [i * 100, 0, 0, 255]).collect();
        let (chain, levels) = mip_chain(&top, 3, 1);
        if levels != 2 {
            return Err(format!(
                "a 3x1 texture has 2 levels under wgpu's cap, got {levels}"
            ));
        }
        // level 1 (0,0): columns 0,1 -> reds 0,100 -> 50; (1,0): column 2 alone -> 200.
        let l1 = &chain[12..20];
        if l1[0] != 50 || l1[1] != 0 || l1[2] != 0 || l1[4] != 200 || l1[5] != 0 {
            return Err(format!("odd edge averages the pixels it has, got {l1:?}"));
        }
        if chain.len() != (3 + 2) * 4 {
            return Err(format!(
                "two levels tightly packed are 20 bytes, got {}",
                chain.len()
            ));
        }
        Ok(())
    }
}
