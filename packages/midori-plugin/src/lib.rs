//! The plugin contract.
//!
//! A midori plugin takes after an akivili plugin — it ships an
//! `akivili.plugin.toml` manifest, schema 1 — with one idea added: a plugin is
//! the interpreter of a part of the fixed scene configuration. The plugin
//! declares which scene node kinds it owns (the `[[scene.kinds]]` section of
//! its manifest), and for every node of one of those kinds the engine hands it
//! the node, raw configuration included, to render.
//!
//! ```text
//! scene document ──► envelope (midori-scene) ──► nodes { id, kind, config, children }
//!                                                        │ kind
//!                                                        ▼
//!                                              PluginRegistry ──► the one plugin that owns the kind
//!                                                        │
//!                                                        ▼
//!                                     plugin.mount(node, &mut MountCtx) ──► Bevy entities
//! ```
//!
//! The crate is the whole contract: the [manifest](manifest) types, the
//! [registry](PluginRegistry), the [`ScenePlugin`] trait and the
//! [dispatcher](mount) that walks a scene. Nothing here knows what any
//! particular kind means.
#![forbid(unsafe_code)]
// `error.rs` moved to midori-scene: it is the scene document layer, and
// holding it here kept every config-validating crate on Bevy.

pub mod manifest;
pub mod mount;
pub mod plugin;
pub mod values;

pub use midori_scene;

pub use manifest::{
    KindSpec, MANIFEST_FILE, MANIFEST_SCHEMA, ManifestError, NATIVE_FORM, PluginForm,
    PluginManifest, SceneSection, Space, bundled_manifest,
};
pub use midori_scene::{MountError, parse_config};
pub use midori_scene::{RawConfig, SceneDocument, SceneIssue, SceneNode};
pub use mount::{
    MountCtx, RefreshCtx, Refreshed, SceneMount, SceneNodeRef, SceneParent, mount_node, mount_nodes,
};
pub use plugin::{KindInfo, PluginRegistry, RegistryError, ScenePlugin};
pub use values::ColorSpec;

/// The time a scene is being shown at, in seconds from the start of its
/// timeline.
///
/// A resource the **application** owns: the windowed lane advances it by each
/// frame's own time, and a still lane sets it with [`SceneClock::at`] so that a
/// picture of second three is the picture of second three however long the
/// renderer took to get there. Plugins that move anything — a keyframed track, a
/// field of particles — ask this clock and not `Time`, which is why a still can
/// be reproduced and a run can be measured.
///
/// It lives in the contract rather than in one plugin because two plugins
/// needing the same clock must not depend on each other.
#[derive(bevy::ecs::resource::Resource, Debug, Clone, Copy, Default, PartialEq)]
pub struct SceneClock {
    /// Seconds since the timeline started.
    pub seconds: f64,
}

impl SceneClock {
    /// A clock standing at `seconds`.
    pub fn at(seconds: f64) -> Self {
        Self { seconds }
    }

    /// Moves it on by a frame's worth of time.
    pub fn advance(&mut self, delta: f64) {
        if delta.is_finite() && delta > 0.0 {
            self.seconds += delta;
        }
    }
}

/// The frame a scene is being shown at, counted from the start of its timeline.
///
/// Most animation should use [`SceneClock`]: motion belongs to elapsed seconds.
/// Some reference renderers, three.js included, also permit frame-dependent
/// animation (`angle += step` in each render call). This resource represents
/// that other clock explicitly instead of pretending a frame rate is a time.
/// A still's `--at N` is always N seconds: the scene's reference `frame_rate`
/// converts it to this frame number. The track chooses which clock it reads, so
/// pipeline compilation cannot move the pose.
#[derive(bevy::ecs::resource::Resource, Debug, Clone, Copy, Default, PartialEq)]
pub struct SceneFrame {
    /// Frames since the timeline started. Fractional values permit sub-frame
    /// evaluation in a still; a running application advances by exactly one.
    pub number: f64,
}

impl SceneFrame {
    /// A frame counter standing at `number`.
    pub fn at(number: f64) -> Self {
        Self { number }
    }

    /// The frame at `seconds` under the scene's reference `frame_rate`.
    pub fn at_seconds(seconds: f64, frame_rate: f64) -> Self {
        Self::at(seconds * frame_rate)
    }

    /// Advances by exactly one rendered frame.
    pub fn advance(&mut self) {
        self.number += 1.0;
    }
}

/// Where a scene's files live.
///
/// A node's `config` names its asset — a model, a font, a sound — by a path
/// relative to the scene document that names it, so that a scene and the
/// files it uses travel together. The engine inserts this before the scene is
/// mounted; a plugin reads it when it needs one of those files.
#[derive(Debug, Clone, Default, PartialEq, Eq, bevy::ecs::resource::Resource)]
pub struct SceneAssets {
    /// The directory the scene document was read from. Empty means "the
    /// process's working directory".
    pub root: std::path::PathBuf,
}

/// A hemisphere light, as three.js defines one: sky and ground colours and the
/// direction the sky is in. Lives here because two plugins need it and plugins
/// may not depend on each other — `midori-light` writes it (the
/// `light.hemisphere` kind), `midori-model` reads it (the Lambert and Phong
/// modes add it to the irradiance exactly as three.js does). Bevy has no
/// hemisphere light, so the PBR path cannot draw one; `validate` says so.
#[derive(Debug, Clone, PartialEq, bevy::ecs::resource::Resource)]
pub struct HemisphereFill {
    /// `sky_colour x intensity`, linear.
    pub sky: bevy::color::LinearRgba,
    /// `ground_colour x intensity`, linear.
    pub ground: bevy::color::LinearRgba,
    /// Unit vector toward the sky — three.js takes it from the light's place.
    pub direction: bevy::math::Vec3,
}

/// What an animation wants a node's MATERIAL to be — three.js's
/// `.material.color` and `.material.opacity` keyframe tracks, which act on the
/// material rather than on the transform. Lives here for the same reason as
/// [`HemisphereFill`]: `midori-anim` writes it (an `anim.track` with
/// `property = "tint"` or `"opacity"`), `midori-model` reads it and folds it
/// into the node's `ModelTint`, which its `redress_changed` already watches.
/// It is a component, not a resource: each node carries its own wish, and a
/// track that stops writing leaves the last value standing (three.js does the
/// same — a clip's last frame persists).
#[derive(Debug, Clone, PartialEq, bevy::ecs::component::Component)]
pub struct MaterialWish {
    /// The material's colour, linear. `None` leaves the colour as it is.
    pub color: Option<bevy::color::LinearRgba>,
    /// The material's opacity, 0..1. `None` leaves the alpha as it is.
    pub opacity: Option<f32>,
}

/// A point light riding on the camera with decay 0 — three.js's
/// `camera.add(new PointLight(color, intensity, 0, 0))`, which many examples
/// use as a headlight. Its irradiance is `colour x intensity` with no falloff,
/// and its direction is from each fragment toward the camera. Lives here for
/// the same reason as [`HemisphereFill`]: `midori-light` writes it, `midori-model`
/// reads it. Bevy has no decay-0 light, so the PBR path cannot draw one.
#[derive(Debug, Clone, PartialEq, bevy::ecs::resource::Resource)]
pub struct HeadlightFill {
    /// `colour x intensity`, linear — the irradiance before N·L.
    pub irradiance: bevy::color::LinearRgba,
}

/// A point or spot lamp in three.js's own units, for the lit modes to draw.
///
/// Bevy's `PointLight`/`SpotLight` carry lumens and serve the PBR path; this
/// component sits on the same entity and carries what three.js's shader reads
/// — candela, a distance cutoff (0 = none), a decay exponent, and for a spot
/// the cone — so `basic.wesl` can compute three.js's attenuation verbatim. It
/// is a component, not a resource: a re-mounted lamp overwrites its own entry.
#[derive(Debug, Clone, PartialEq, bevy::ecs::component::Component)]
pub struct PlacedLight {
    /// Where the lamp stands, world space.
    pub position: bevy::math::Vec3,
    /// `colour x intensity` (candela), linear.
    pub color: bevy::color::LinearRgba,
    /// three.js `distance`: the cutoff beyond which the lamp is dark; 0 = none.
    pub cutoff: f32,
    /// three.js `decay`: the exponent on the distance falloff (2 = physical).
    pub decay: f32,
    /// Whether the lamp casts shadows. `basic.wesl` casts none, so a lit-mode
    /// material beside a shadow-casting lamp would lose the shadow silently —
    /// the dress guard refuses the lit modes for such a scene.
    pub shadows: bool,
    /// `None` for a point lamp; for a spot, the unit vector from the target
    /// toward the lamp, the cosine of the cone angle and the cosine of the
    /// penumbra edge (`cos(angle x (1 - penumbra))`).
    pub spot: Option<SpotCone>,
}

/// A spot's cone, as three.js's `WebGLLights` packs it.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotCone {
    /// Unit vector from the target toward the lamp — the axis the cone is
    /// measured against, as three.js's `WebGLLights` packs it.
    pub direction: bevy::math::Vec3,
    /// `cos(angle)`: the cone's hard edge.
    pub cone_cos: f32,
    /// `cos(angle x (1 - penumbra))`: where the soft edge begins.
    pub penumbra_cos: f32,
}

/// How many placed lamps the lit modes can draw. A uniform holds them; the
/// scene with more than this draws the rest on the PBR path alone.
pub const MAX_PLACED_LIGHTS: usize = 16;

/// An image the scene is waiting for — the skybox's faces, for instance.
///
/// The still tool counts these the way it counts scene assets: a capture is
/// not requested while one is loading, and one that never loads fails the
/// still instead of drawing the scene without it. Defined here because the
/// engine spawns it and the CLI reads it, and the two may not depend on each
/// other's internals.
#[derive(Debug, Clone, PartialEq, bevy::ecs::component::Component)]
pub struct SceneImage(pub bevy::asset::Handle<bevy::image::Image>);

/// A glTF asset a scene node holds on purpose: the model plays one of the
/// file's own animation clips, and the clips live in the file's glTF asset —
/// which the model mounts through bevy_scene's WorldAsset route, whose glTF
/// intermediate drops when nothing holds it (and with the glTF go the clips).
/// The capture's `watch_assets` collects these so a still waits for the load.
#[derive(Debug, Clone, bevy::ecs::component::Component)]
pub struct SceneGltfSource(pub bevy::asset::Handle<bevy::gltf::Gltf>);

/// The scene's environment as one equirectangular image, once its source is
/// in — what `envmap = true` models reflect (the light plugin writes it, the
/// model plugin reads it). Eight-bit images are sRGB; an .hdr stays float.
#[derive(Debug, Clone, PartialEq, bevy::ecs::resource::Resource)]
pub struct SceneEquirect(pub bevy::asset::Handle<Image>);

/// The images the scene's `[[cameras]]` draw into, by the id the document
/// gave each (the engine writes this once the cameras are mounted; any
/// plugin whose node shows a named image reads it — a `shape.rect` with
/// `image = "<id>"`, the "screen" that shows what an offscreen camera sees).
#[derive(Debug, Default, Clone, bevy::ecs::resource::Resource)]
pub struct OffscreenImages(pub std::collections::BTreeMap<String, bevy::asset::Handle<Image>>);

/// The document's skybox once its images are in: an equirectangular image for
/// the model plugin to hang behind the scene (`[camera.skybox]`). Six cube
/// faces are resampled into one image before this is set. The engine writes
/// it, the model plugin reads it; the two may not depend on each other.
#[derive(Debug, Clone, PartialEq, bevy::ecs::resource::Resource)]
pub struct SkyboxRequest(pub bevy::asset::Handle<bevy::image::Image>);

// Six cube faces as one equirectangular image — three.js's file-cube
// convention, with the x mirror WebGLBackground applies — shared by the
// engine's skybox and the light plugin's environment, so the two never drift.
use bevy::asset::RenderAssetUsages;
use bevy::image::Image;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};

/// Resamples six cube faces (each `size x size`, RGBA8, in three.js's
/// `CubeTextureLoader` order: +x, -x, +y, -y, +z, -z) into one equirectangular
/// image of `4 x size` by `2 x size`, which is what the sky material samples
/// with three.js's own `equirectUv`.
///
/// The mapping is three.js's, exactly. WebGLBackground draws a file cube
/// through `diag(-1, 1, 1)` (`WebGLBackground.js`, `_m`), so every direction
/// is mirrored in x before it indexes the cube; the cube itself is the
/// standard one (face +x: s runs toward -z, t toward -y; -x: s toward +z;
/// +y: s toward +x, t toward +z; -y: s toward +x, t toward -z; +z: s toward
/// -x; -z: s toward +x; t toward -y throughout), with a face's row 0 at t = 0.
/// Nearest-texel sampling keeps flat probe faces flat; a real sky has no
/// texel-sharp features to blur at this resolution either.
pub fn faces_to_equirect(faces: [&[u8]; 6], size: usize) -> Vec<u8> {
    let (w, h) = (size * 4, size * 2);
    let mut out = vec![0u8; w * h * 4];
    const TAU: f32 = std::f32::consts::TAU;
    for row in 0..h {
        let v = 1.0 - (row as f32 + 0.5) / h as f32;
        let theta = (v - 0.5) * std::f32::consts::PI;
        let (sin_t, cos_t) = theta.sin_cos();
        for col in 0..w {
            let phi = ((col as f32 + 0.5) / w as f32 - 0.5) * TAU;
            // equirectUv inverted: u = atan2(z, x) / 2pi + 0.5, v = asin(y) / pi + 0.5
            let (x, y, z) = (cos_t * phi.cos(), sin_t, cos_t * phi.sin());
            // three.js's mirror for a file cube
            let (x, y, z) = (-x, y, z);
            // Where in that face, by the layout three.js's background showed for
            // an asymmetric cube (round 60: six faces of four distinct quadrants,
            // each face read on a 3x3 grid from six views, then fitted): the GL
            // convention for +X, −X, +Y and −Y, and mirrored in s for +Z and −Z
            // (the images load with no row flip, and three.js's own face frames
            // differ from the spec's on the two Z faces).
            let (face, s, t) = if x.abs() >= y.abs() && x.abs() >= z.abs() {
                if x > 0.0 {
                    (0usize, -z / x.abs(), -y / x.abs())
                } else {
                    (1, z / x.abs(), -y / x.abs())
                }
            } else if y.abs() >= z.abs() {
                if y > 0.0 {
                    (2, x / y.abs(), z / y.abs())
                } else {
                    (3, x / y.abs(), -z / y.abs())
                }
            } else if z > 0.0 {
                (4, x / z.abs(), -y / z.abs())
            } else {
                (5, -x / z.abs(), -y / z.abs())
            };
            let fc = (((s + 1.0) * 0.5 * (size as f32 - 1.0)).round() as usize).min(size - 1);
            let fr = (((t + 1.0) * 0.5 * (size as f32 - 1.0)).round() as usize).min(size - 1);
            let src_i = (fr * size + fc) * 4;
            let dst_i = (row * w + col) * 4;
            out[dst_i..dst_i + 4].copy_from_slice(&faces[face][src_i..src_i + 4]);
        }
    }
    out
}

/// Builds a plain 2D `Image` from tightly packed RGBA8 pixels.
pub fn equirect_image(data: Vec<u8>, width: u32, height: u32) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    // The model plugin's mip system gives a chain to images that came from a
    // file or carry this label; a composed skybox came from neither.
    image.texture_descriptor.label = Some(SKYBOX_LABEL);
    image
}

/// Builds a 2D sRGB `Image` whose data is a complete mip chain — level 0
/// first, then each level a quarter the one above — `levels` deep.
///
/// `Image::new` asserts a single level's worth of bytes; this is for a chain
/// that was made by hand (three.js's `cubeTexture.mipmaps`), which is
/// complete as it is and must not be regenerated: `mip_level_count` says so
/// to the model plugin's mipmap system, which touches single-level images.
pub fn image_with_chain(data: Vec<u8>, width: u32, height: u32, levels: u32) -> Image {
    let mut image = Image::new_uninit(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.data = Some(data);
    image.texture_descriptor.mip_level_count = levels.max(1);
    image
}

/// The label the engine's skybox puts on the equirect image it composes, so
/// the model plugin's mip system (which touches only images that came from a
/// file) recognises it as its own. Defined here: the engine writes it, the
/// model plugin reads it.
pub const SKYBOX_LABEL: &str = "midori-skybox";

impl SceneAssets {
    /// The assets of a scene read from `document`, resolved against `root`.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self { root: root.into() }
    }
}
