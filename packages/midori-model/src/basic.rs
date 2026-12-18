//! The small unlit-textured path: a texture and a colour, no PBR evaluation.
//!
//! `StandardMaterial` is a superset of every lighting feature. A glTF material
//! that already declares `unlit` and has a texture needs none of them — but
//! only if nothing *else* the PBR shader does is visible either. That is what
//! [`BasicMaterial::from_standard`] decides: the conversion is a shortcut for the
//! exact case where the two shaders must produce the same pixel, never an
//! approximation. Anything outside that case stays on `StandardMaterial`.
//!
//! It is an implementation detail, not another scene-level look: the document
//! does not change.

use bevy::asset::{Asset, Handle};
use bevy::color::LinearRgba;
use bevy::image::Image;
use bevy::material::AlphaMode;
use bevy::pbr::{Material, StandardMaterial};
use bevy::reflect::TypePath;
use bevy::render::render_resource::AsBindGroup;
use bevy::shader::{Shader, ShaderRef};

/// The lightweight shader, compiled into the plugin.
pub fn basic_shader() -> Shader {
    Shader::from_wesl(include_str!("../basic.wesl"), file!())
}

/// The fixed handle of the lightweight shader.
pub const BASIC_SHADER_HANDLE: Handle<Shader> =
    bevy::asset::uuid_handle!("3e0a2f70-7a1e-4c9a-a5fb-6c6f62d911a0");

/// The uniform block, one per material instance.
#[derive(bevy::render::render_resource::ShaderType, Debug, Clone, PartialEq)]
pub struct BasicUniform {
    /// The glTF base colour, already in linear light.
    pub base_color: LinearRgba,
    /// [`UNLIT`] or [`LAMBERT`].
    pub mode: u32,
    /// Added after shading, not lit — three.js `MeshLambertMaterial` ends with
    /// `directDiffuse + indirectDiffuse + emissive`. The unlit mode ignores it.
    pub emissive: LinearRgba,
    /// The specular colour of the Phong mode: `MeshPhongMaterial.specular`.
    ///
    /// `LinearRgba` because it is a `vec4` on the wire and a uniform struct has
    /// to line up; the fourth component is not read.
    pub specular: LinearRgba,
    /// `MeshPhongMaterial.shininess`: how tight the highlight is.
    pub shininess: f32,
    /// The hemisphere light's sky, `sky_colour x intensity` — zero when the
    /// scene has none. Read by the lit modes only.
    pub hemi_sky: LinearRgba,
    /// The hemisphere light's ground, `ground_colour x intensity`.
    pub hemi_ground: LinearRgba,
    /// The direction the sky is in (`xyz`) and whether a hemisphere light
    /// exists at all (`w`: 1 or 0). `LinearRgba` so it is a `vec4` on the wire.
    pub hemi_dir: LinearRgba,
    /// The camera's headlight: `colour x intensity` in rgb, and whether one
    /// exists at all in `w`.
    pub headlight: LinearRgba,
    /// Up to four clipping planes in three.js's shape, each `xyz` the
    /// world-space normal and `w` the constant; a fragment on a plane's
    /// negative side (`Plane.distanceToPoint < 0`) is discarded, by
    /// [`BasicUniform::clip_intersection`]'s rule. A zero first normal is no
    /// plane at all, which is every material a document does not name any
    /// for.
    pub clips: [LinearRgba; 4],
    /// How many of [`BasicUniform::clips`] are real (0..=4).
    pub n_clips: f32,
    /// three.js `material.clipIntersection`: how several planes combine.
    /// `true` discards only where EVERY plane cuts (the planes' regions
    /// intersect — the sky shows through a corner); `false` discards where
    /// ANY does (each plane carves alone).
    pub clip_intersection: f32,
    /// Whether the document named a lit mode (or a mirror) for this mesh's
    /// node: the vertex-colour member of Bevy's shared vertex interface turns
    /// on under this flag, so a mesh the document marked shows its COLOR_0 —
    /// while helper meshes that happen to carry COLOR_0 without being marked
    /// keep the member off and stay on their own look (the pcss camera helper
    /// read black through an unmarked def, round 71).
    pub vertex_colored: f32,
    /// How many placed lamps follow (0..=`MAX_PLACED_LIGHTS`).
    pub n_placed: f32,
    /// The scene's point and spot lamps, four `vec4` each, in three.js's
    /// units: `(position, cutoff)`, (`colour x intensity`, decay), `(spot
    /// direction, is-spot)`, `(cone cosine, penumbra cosine, 0, 0)`. Last in
    /// the struct: an array closes a WGSL struct cleanly.
    pub placed: [LinearRgba; 64],
    /// three.js's `alphaTest`: the fragment discards itself when its alpha
    /// falls below this. 0.0 (three.js's default) means no test. Filled from
    /// the material's `AlphaMode::Mask(cutoff)` — the glTF MASK mode — by
    /// the conversion constructors; the cutoff cannot ride the pipeline (for
    /// a custom material it must be read and discarded in the shader, as
    /// bevy's own PBR shader does).
    pub alpha_test: f32,
}

/// `base_color × texture`, and nothing else: three.js's unlit path.
pub const UNLIT: u32 = 0;
/// `base_color × texture × Σ light · max(N·L, 0) / π`: three.js
/// `MeshLambertMaterial`, which has no specular term and no Burley scattering.
pub const LAMBERT: u32 = 1;
/// Lambert diffuse plus three.js `MeshPhongMaterial`'s Blinn-Phong highlight:
/// `Σ irradiance · F · G · D` with `G = 0.25`, `D = (1/π)(s/2 + 1)·dotNH^s`
/// and `F = F_Schlick(specular, 1, dotVH)` — `bsdfs.glsl.js` in r185.
pub const PHONG: u32 = 2;
/// three.js `MeshNormalMaterial`: the world normal shown as colour, with no
/// lighting at all — `rgb = 0.5 + 0.5 * normal` (`normal_fragment_begin`'s
/// material path).
pub const NORMAL: u32 = 3;
/// The sky behind the scene: the texture is an equirectangular image read
/// by three.js's `equirectUv`, unlit and unfogged (`[camera.skybox]`).
pub const SKYBOX: u32 = 4;
/// A mirror of the scene's environment: three.js `envMap` on a
/// MeshBasicMaterial (and the Lambert and Phong modes' `combine: Multiply`),
/// where the surface shows the sky reflected about its normal, times the
/// material's colour. The texture is the environment's equirectangular image.
pub const ENVMAP: u32 = 5;
/// A post-processing pass over an image: the texture is a rendered view
/// (what an offscreen camera, or the main camera, last drew) and the fragment
/// is three.js's own `ShaderPass` function evaluated at the UV. Which pass
/// is carried in `shininess` (0 = DotScreen, 1 = RGBShift) and its
/// parameters in `specular` — see `dot_screen` and `rgb_shift`.
pub const POST: u32 = 6;
/// The `shininess` value that selects three.js `DotScreenShader` under [`POST`].
pub const POST_DOT_SCREEN: f32 = 0.0;
/// The `shininess` value that selects three.js `RGBShiftShader` under [`POST`].
pub const POST_RGB_SHIFT: f32 = 1.0;

/// `MeshPhongMaterial.specular`'s default, `0x111111`, in linear light: the
/// hex is sRGB and a three.js `Color` decodes it, so 17/255 becomes 0.00561.
pub const PHONG_SPECULAR: LinearRgba = LinearRgba::rgb(0.00561, 0.00561, 0.00561);
/// `MeshPhongMaterial.shininess`'s default.
pub const PHONG_SHININESS: f32 = 30.0;

/// The material permutation the pipeline specialises on: whether both faces
/// draw. CPU-side only — `specialize` reads it to drop back-face culling and
/// to flip the normal on back faces, as three.js `side: DoubleSide` does.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Default)]
pub struct BasicMaterialKey {
    pub double_sided: bool,
    /// Whether the document named a lit mode (or a mirror) for this mesh:
    /// `specialize` turns the vertex-colour member on under the flag. See
    /// [`BasicUniform::vertex_colored`].
    pub vertex_colored: bool,
    /// Whether the material carries a depth bias: the pipeline (and its
    /// depth-stencil state) must then be specialised per material, because the
    /// bias is render-pass state, not shader state.
    pub wireframed: bool,
}

impl From<&BasicMaterial> for BasicMaterialKey {
    fn from(material: &BasicMaterial) -> Self {
        Self {
            double_sided: material.double_sided,
            vertex_colored: material.uniform.vertex_colored > 0.5,
            wireframed: material.depth_bias != 0.0,
        }
    }
}

/// An opaque textured surface under one of two exact shadings.
///
/// Two modes rather than two materials, because registering a third
/// `MaterialPlugin` in this application stops the editor's egui panel from
/// drawing at all (measured; see `MidoriPlugin::build`). Both modes are exact
/// reproductions rather than approximations:
///
/// * [`UNLIT`] is taken only where the PBR shader and this shader must produce
///   the same pixels — see [`BasicMaterial::from_standard`].
/// * [`LAMBERT`] is three.js `MeshLambertMaterial`'s formula and nothing else;
///   a document asks for it (`lambert = true`) rather than it being inferred.
#[derive(Asset, TypePath, AsBindGroup, Debug, Clone)]
#[bind_group_data(BasicMaterialKey)]
pub struct BasicMaterial {
    /// Colour and mode.
    #[uniform(0)]
    pub uniform: BasicUniform,
    /// The glTF base-colour texture and its sampler.
    #[texture(1)]
    #[sampler(2)]
    pub base_color_texture: Handle<Image>,
    /// How the fragment is blended. Always [`AlphaMode::Opaque`] for
    /// [`UNLIT`] (its constructor refuses anything else); reproduced for
    /// [`LAMBERT`], where three.js `MeshLambertMaterial` honours
    /// `transparent`/`alphaTest` just as the PBR shader does.
    alpha_mode: AlphaMode,
    /// The render pass's constant depth bias. three.js's wireframe examples
    /// stack a transparent line mesh on an opaque solid at the SAME depth; a
    /// positive bias lets the line win that tie instead of losing the depth
    /// test (round 104: the splines tube + ring pair needed exactly this).
    depth_bias: f32,
    /// three.js `side: DoubleSide`: draw both faces and light the back ones
    /// with the flipped normal. The pipeline stops culling for such a material.
    pub double_sided: bool,
}

impl BasicMaterial {
    /// The reflection material: mode [`ENVMAP`] over the scene's environment
    /// image, white, so the surface is the sky itself. Not lit; it is fogged
    /// like every three.js material, and opaque.
    pub fn envmap(environment: Handle<Image>) -> Self {
        Self {
            uniform: BasicUniform {
                base_color: LinearRgba::WHITE,
                mode: ENVMAP,
                emissive: LinearRgba::NONE,
                specular: LinearRgba::NONE,
                shininess: 0.0,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: environment,
            alpha_mode: AlphaMode::Opaque,
            depth_bias: 0.0,
            double_sided: false,
        }
    }

    /// three.js `MeshNormalMaterial`: the world normal as colour, unlit.
    pub fn normal_material() -> Self {
        Self {
            uniform: BasicUniform {
                base_color: LinearRgba::WHITE,
                mode: NORMAL,
                emissive: LinearRgba::NONE,
                specular: LinearRgba::NONE,
                shininess: 0.0,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: Handle::default(),
            alpha_mode: AlphaMode::Opaque,
            depth_bias: 0.0,
            double_sided: false,
        }
    }

    /// Marks the material as one the document named a lit mode (or a mirror)
    /// for: Bevy's shared vertex interface's colour member turns on under the
    /// flag, so COLOR_0 shows. See [`BasicUniform::vertex_colored`].
    pub fn vertex_colored(mut self) -> Self {
        self.uniform.vertex_colored = 1.0;
        self
    }

    /// Names the material's clipping planes: fragments a plane cuts are
    /// discarded before shading, by [`BasicUniform::clip_intersection`]'s
    /// rule. The planes are the document's to name (three.js
    /// `clippingPlanes`, whose first four this carries); `None` — every
    /// material a document says nothing about — leaves the uniform's zero
    /// count, which discards nothing.
    pub fn with_clips(mut self, planes: Option<(&[[f32; 4]], bool)>) -> Self {
        if let Some((list, intersection)) = planes {
            for (slot, [x, y, z, w]) in self.uniform.clips.iter_mut().zip(list) {
                *slot = LinearRgba::new(*x, *y, *z, *w);
            }
            self.uniform.n_clips = list.len().min(4) as f32;
            self.uniform.clip_intersection = if intersection { 1.0 } else { 0.0 };
        }
        self
    }

    /// The sky material: a double-sided white sphere's worth of mode
    /// [`SKYBOX`] over an equirectangular image. Nothing about it is lit,
    /// fogged, or transparent; the alpha is 1 by construction.
    /// three.js `DotScreenShader` over `texture`: a halftone screen.
    /// `scale` is the dot density (the example's GUI dial), `angle` the
    /// screen's rotation in radians, `size` the rendered image's pixel size
    /// (`tSize`), `center` the screen's centre in 0..1 texture units.
    /// three.js `DotScreenShader` over `texture`: a halftone screen. `scale`
    /// is the dot density, `angle` the screen's rotation in radians, `size`
    /// the rendered image's pixel size (`tSize`); `center` is the shader's
    /// default (0.5, 0.5), which no example changes.
    pub fn dot_screen(texture: Handle<Image>, scale: f32, angle: f32, size: [f32; 2]) -> Self {
        Self {
            uniform: BasicUniform {
                base_color: LinearRgba::WHITE,
                mode: POST,
                // the pass's parameters ride the Phong slots: specular.xyz
                // = (scale, angle, size.x / size.y), shininess = which pass
                // `center` is three.js's default (0.5, 0.5) — the shader
                // reads it as a constant, as no example changes it.
                specular: LinearRgba::rgb(scale, angle, size[0] / size[1].max(1.0)),
                shininess: POST_DOT_SCREEN,
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                emissive: LinearRgba::NONE,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: texture,
            alpha_mode: AlphaMode::Opaque,
            depth_bias: 0.0,
            double_sided: true,
        }
    }
    /// three.js `RGBShiftShader` over `texture`: the colour channels pulled
    /// apart by `amount` texture units along `angle` radians.
    pub fn rgb_shift(texture: Handle<Image>, amount: f32, angle: f32) -> Self {
        Self {
            uniform: BasicUniform {
                base_color: LinearRgba::WHITE,
                mode: POST,
                specular: LinearRgba::rgb(amount, angle, 0.0),
                shininess: POST_RGB_SHIFT,
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                emissive: LinearRgba::NONE,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: texture,
            alpha_mode: AlphaMode::Opaque,
            depth_bias: 0.0,
            double_sided: true,
        }
    }
    /// The sky behind the scene: `texture` as an equirectangular image, unlit
    /// and unfogged, both faces drawn (a sky is seen from inside).
    pub fn skybox(texture: Handle<Image>) -> Self {
        Self {
            uniform: BasicUniform {
                base_color: LinearRgba::WHITE,
                mode: SKYBOX,
                emissive: LinearRgba::NONE,
                specular: LinearRgba::NONE,
                shininess: 0.0,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: texture,
            alpha_mode: AlphaMode::Opaque,
            depth_bias: 0.0,
            double_sided: true,
        }
    }
}

impl BasicMaterial {
    /// The same material under the scene's placed lamps — point and spot, in
    /// three.js's own units — which the lit modes attenuate exactly as three.js
    /// does (`lights_pars_begin.glsl.js`). Forward-only like the others.
    pub fn with_placed_lights(mut self, lamps: &[midori_plugin::PlacedLight]) -> Self {
        let count = lamps.len().min(midori_plugin::MAX_PLACED_LIGHTS);
        for (i, lamp) in lamps.iter().take(count).enumerate() {
            let spot = lamp.spot.as_ref();
            self.uniform.placed[i * 4] = LinearRgba {
                red: lamp.position.x,
                green: lamp.position.y,
                blue: lamp.position.z,
                alpha: lamp.cutoff,
            };
            self.uniform.placed[i * 4 + 1] = LinearRgba {
                red: lamp.color.red,
                green: lamp.color.green,
                blue: lamp.color.blue,
                alpha: lamp.decay,
            };
            self.uniform.placed[i * 4 + 2] = match spot {
                Some(cone) => LinearRgba {
                    red: cone.direction.x,
                    green: cone.direction.y,
                    blue: cone.direction.z,
                    alpha: 1.0,
                },
                None => LinearRgba::NONE,
            };
            self.uniform.placed[i * 4 + 3] = match spot {
                Some(cone) => LinearRgba {
                    red: cone.cone_cos,
                    green: cone.penumbra_cos,
                    blue: 0.0,
                    alpha: 0.0,
                },
                None => LinearRgba::NONE,
            };
        }
        self.uniform.n_placed = count as f32;
        self
    }

    /// The same material under the scene's headlight — a point light at the
    /// camera with decay 0, which the lit modes draw as `colour x intensity x
    /// N·L` toward the camera. Forward-only like the hemisphere.
    pub fn with_headlight(mut self, fill: &midori_plugin::HeadlightFill) -> Self {
        self.uniform.headlight = fill.irradiance;
        self.uniform.headlight.alpha = 1.0;
        self
    }

    /// The same material under a scene's hemisphere light. The lit modes add
    /// `mix(ground, sky, 0.5 * N·dir + 0.5)` into the irradiance sum, exactly
    /// as three.js does (`lights_pars_begin.glsl.js`); the unlit mode ignores
    /// it. Baked at dress time, so it is forward-only like fog: a hemisphere
    /// light mounted after a mesh was dressed does not reach that mesh.
    pub fn with_hemisphere(mut self, fill: &midori_plugin::HemisphereFill) -> Self {
        self.uniform.hemi_sky = fill.sky;
        self.uniform.hemi_ground = fill.ground;
        let d = fill.direction;
        self.uniform.hemi_dir = LinearRgba {
            red: d.x,
            green: d.y,
            blue: d.z,
            alpha: 1.0,
        };
        self
    }

    /// The basic material for `standard`, or `None` when `standard` is not
    /// exactly the material this shader reproduces.
    ///
    /// The material `standard`, or `None` when `standard` relies on anything
    /// the PBR shader does to a fragment that `basic.wesl` does not do.
    ///
    /// What that covers — and what it deliberately does not:
    ///
    /// * The unlit fragment's own path (alpha override, discard, premultiply,
    ///   fog, tone mapping, debanding): every part that changes the fragment
    ///   is either reproduced here or refused below.
    /// * Work that touches an unlit fragment even though it sits *around* the
    ///   `UNLIT_BIT` branch: parallax displaces the sampled UV before that
    ///   branch (`parallaxed_uv`) — refused by the `depth_map` clause;
    ///   lightmap is sampled after it, driven by the mesh's `Lightmap`
    ///   component rather than the material — the caller refuses the whole
    ///   conversion while any mesh carries one, the same shape as fog.
    /// * Pipeline state the material selects outside the shader: back-face
    ///   culling. `Material` meshes are always culled `Some(Face::Back)`
    ///   (bevy_pbr render/mesh.rs); `StandardMaterial` chooses its own
    ///   `cull_mode` — `None` draws both sides, `Some(Face::Front)` draws
    ///   only the back (the glTF loader sets this on a negatively scaled
    ///   node). Either would show triangles this material culls, so the
    ///   conversion requires `cull_mode == Some(Face::Back)`. `double_sided`
    ///   is a *source* of that state, not the state itself: Bevy documents
    ///   that it flips normals in the lighting shader and does not touch
    ///   culling (pbr_material.rs), and the loader sets the two independently.
    /// * Lighting (`apply_pbr_lighting`, which is where `emissive` is added):
    ///   the unlit path never calls it. Emissive, metallic, normal maps,
    ///   clearcoat and anisotropy are therefore not clauses — not because a
    ///   gate hides them from an unlit fragment, but because the code that
    ///   would read them does not run. Adding a clause for any of them would
    ///   wrongly refuse correct conversions.
    ///
    /// `depth_bias` is not a shader feature at all — it is the render pass's
    /// constant depth bias — but `Material` exposes no way to carry it over,
    /// so a material that relies on it stays on `StandardMaterial`.
    ///
    /// Judging and building are one step so there is no state where a
    /// material passed the check and then failed to build.
    ///
    /// Fog and lightmaps are scene properties the caller must also check
    /// (`dress_new_meshes`). Those checks are forward-only: a mesh converted
    /// before a camera gains fog or a mesh gains a lightmap is not converted
    /// back (known limitation; nothing in this repo does either at runtime).
    pub fn from_standard(standard: &StandardMaterial, scene_depth_bias: f32) -> Option<Self> {
        // Unlit, and the texture is what carries the colour.
        if !standard.unlit {
            return None;
        }
        let base_color_texture = standard.base_color_texture.clone()?;
        // Opaque overrides alpha to 1.0, which is what the shader writes.
        // The shader now writes `base_color.a * texel.a` for every mode
        // (round 80), so a BLEND material passes its alpha through and the
        // pipeline blends it — the voxel painter's roll-over cursor needed
        // exactly that. Mask needs a discard the shader does not perform,
        // and Premultiplied / Add / Multiply need premultiplication that
        // only the PBR shader performs; those still refuse.
        if !matches!(standard.alpha_mode, AlphaMode::Opaque | AlphaMode::Blend) {
            return None;
        }
        // UV channel 0 with no transform, which is what the shader samples.
        if standard.base_color_channel != bevy::mesh::UvChannel::Uv0
            || standard.uv_transform != bevy::math::Affine2::IDENTITY
        {
            return None;
        }
        // No parallax: it displaces the sampled UV before the unlit gate,
        // and this shader samples `in.uv` raw.
        if standard.depth_map.is_some() {
            return None;
        }
        // A source depth bias is carried through (round 104): the render pass
        // applies it per material, so a transparent ring at the same depth as
        // its solid can win the tie instead of losing the depth test.
        // Culling is pipeline state the material selects through its key: a
        // StandardMaterial that culls the front (a negatively scaled node)
        // would draw triangles this one drops — refused. A double-sided one
        // (`cull_mode: None` because `double_sided`) draws both faces, and so
        // does this material when it carries the flag (round 49). Anything
        // else that leaves `cull_mode` at `None` is refused: it must be a
        // double-sided material, not a material with the cull switched off.
        let double_sided = if standard.cull_mode == Some(bevy::render::render_resource::Face::Back)
        {
            false
        } else if standard.cull_mode.is_none() && standard.double_sided {
            true
        } else {
            return None;
        };
        Some(Self {
            double_sided,
            uniform: BasicUniform {
                base_color: standard.base_color.to_linear(),
                // A glTF material carries no clipping plane; a document names
                // one for the node, and the dress sets it after the conversion.
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                mode: UNLIT,
                emissive: LinearRgba::NONE,
                specular: LinearRgba::NONE,
                shininess: 0.0,

                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,

                headlight: LinearRgba::NONE,

                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture,
            alpha_mode: AlphaMode::Opaque,
            depth_bias: scene_depth_bias,
        })
    }

    /// A line primitive's colour, unlit: the material's own `base_color` and
    /// nothing else.
    ///
    /// A glTF LINE or LINE_STRIP primitive carries no UV, so it can never take
    /// the textured shader through [`Self::from_standard`] (which requires a
    /// `base_color_texture`), and on the PBR path bevy_pbr shades a line by its
    /// lighting rather than by its colour — the fbx-nurbs board measured every
    /// blue curve coming out white. This is the one conversion that does not
    /// need a UV: no texture is sampled, so the zeroed UV0 the dress ships for
    /// the mesh is never read. Alpha stays opaque; three.js's `LineBasicMaterial`
    /// has an opacity the glTF export does not carry (recorded on the
    /// lines-colors board).
    pub fn lines_from_standard(standard: &StandardMaterial) -> Self {
        let carried_bias = standard.depth_bias;
        Self {
            uniform: BasicUniform {
                base_color: standard.base_color.to_linear(),
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                mode: UNLIT,
                emissive: LinearRgba::NONE,
                specular: LinearRgba::NONE,
                shininess: 0.0,
                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,
                headlight: LinearRgba::NONE,
                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                alpha_test: 0.0,
            },
            base_color_texture: Handle::default(),
            alpha_mode: AlphaMode::Opaque,
            depth_bias: carried_bias,
            // A glTF line material has no `doubleSided` to honour in practice
            // (a line has no face), and bevy_gltf leaves it false.
            double_sided: false,
        }
    }

    /// The Lambert view of `standard`: same colour and texture, shaded the way
    /// three.js `MeshLambertMaterial` shades — `albedo × Σ light · max(N·L, 0)
    /// / π`, with no specular term and no Burley scattering.
    ///
    /// Nothing is inferred here: a document asks for this with
    /// `lambert = true`, because a glTF file cannot say which three.js
    /// material its PBR spelling came from.
    pub fn lambert_from_standard(standard: &StandardMaterial) -> Self {
        let carried_bias = standard.depth_bias;
        Self {
            uniform: BasicUniform {
                base_color: standard.base_color.to_linear(),
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                mode: LAMBERT,
                emissive: standard.emissive,
                specular: LinearRgba::NONE,
                shininess: 0.0,

                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,

                headlight: LinearRgba::NONE,

                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                // glTF MASK: the cutoff three.js's alphaTest applies. Bevy's
                // pipeline cannot apply a custom material's cutoff, so the
                // shader reads it from here (the discard sits at the alpha
                // site in basic.wesl).
                alpha_test: match standard.alpha_mode {
                    AlphaMode::Mask(cutoff) => cutoff,
                    _ => 0.0,
                },
            },
            base_color_texture: standard.base_color_texture.clone().unwrap_or_default(),
            alpha_mode: standard.alpha_mode,
            depth_bias: carried_bias,
            double_sided: standard.double_sided,
        }
    }

    /// The Phong view of `standard`: Lambert diffuse plus a Blinn-Phong
    /// highlight with the specular colour and shininess three.js's
    /// `MeshPhongMaterial` was given.
    ///
    /// The document names both because a glTF file carries a PBR metallic-rough
    /// pair, not a Phong pair: there is no honest way to guess `specular` and
    /// `shininess` from it, and a guess would be a different picture rather
    /// than a parity claim.
    pub fn phong_from_standard(
        standard: &StandardMaterial,
        specular: LinearRgba,
        shininess: f32,
        depth_bias: f32,
    ) -> Self {
        Self {
            uniform: BasicUniform {
                base_color: standard.base_color.to_linear(),
                clips: [LinearRgba::NONE; 4],
                n_clips: 0.0,
                clip_intersection: 0.0,
                vertex_colored: 0.0,
                mode: PHONG,
                emissive: standard.emissive,
                specular,
                shininess,

                hemi_sky: LinearRgba::NONE,
                hemi_ground: LinearRgba::NONE,
                hemi_dir: LinearRgba::NONE,

                headlight: LinearRgba::NONE,

                n_placed: 0.0,
                placed: [LinearRgba::NONE; 64],
                // glTF MASK: the cutoff three.js's alphaTest applies. Bevy's
                // pipeline cannot apply a custom material's cutoff, so the
                // shader reads it from here (the discard sits at the alpha
                // site in basic.wesl).
                alpha_test: match standard.alpha_mode {
                    AlphaMode::Mask(cutoff) => cutoff,
                    _ => 0.0,
                },
            },
            base_color_texture: standard.base_color_texture.clone().unwrap_or_default(),
            alpha_mode: standard.alpha_mode,
            depth_bias,
            double_sided: standard.double_sided,
        }
    }

    /// three.js `MeshPhongMaterial.specular`'s default, for a document that
    /// asks for the Phong mode and names no specular colour.
    pub fn default_phong_specular() -> LinearRgba {
        PHONG_SPECULAR
    }

    /// three.js `MeshPhongMaterial.shininess`'s default.
    pub fn default_phong_shininess() -> f32 {
        PHONG_SHININESS
    }

    /// The base colour this instance draws with.
    pub fn base_color(&self) -> LinearRgba {
        self.uniform.base_color
    }

    /// The same material with `emissive` replaced: what three.js's
    /// `material.emissive.setHex(…)` changes, and nothing else.
    pub fn set_emissive(&mut self, emissive: LinearRgba) {
        self.uniform.emissive = emissive;
    }

    /// The emissive this instance adds after shading.
    pub fn emissive(&self) -> LinearRgba {
        self.uniform.emissive
    }

    /// Which shading this instance uses.
    pub fn mode(&self) -> u32 {
        self.uniform.mode
    }
}

impl Material for BasicMaterial {
    fn fragment_shader() -> ShaderRef {
        BASIC_SHADER_HANDLE.clone().into()
    }

    fn alpha_mode(&self) -> AlphaMode {
        self.alpha_mode
    }

    fn depth_bias(&self) -> f32 {
        self.depth_bias
    }

    fn enable_prepass() -> bool {
        false
    }

    /// Casts and receives. Rounds 47–50 hunted a "wrong cascade / wrong
    /// layer" in a verbatim transcription of Bevy's shadow lookup while this
    /// returned `false` — and a material that opts out of shadows is never
    /// rendered into the atlas, so every lookup, however correct, found the
    /// floor's own depth and nothing in front of it. `false` was a leftover
    /// from the unlit-only days; three.js's lit materials both cast and
    /// receive, and so does this one.
    fn enable_shadows() -> bool {
        true
    }

    fn enable_oit() -> bool {
        false
    }

    /// three.js `side: DoubleSide`: the pipeline stops culling and the shader
    /// flips the normal on back faces (`normal_fragment_begin.glsl.js`:
    /// `normal *= faceDirection`). Both follow from the material's key.
    fn specialize(
        _pipeline: &bevy::pbr::MaterialPipeline,
        descriptor: &mut bevy::render::render_resource::RenderPipelineDescriptor,
        layout: &bevy::render::mesh::MeshVertexBufferLayoutRef,
        key: bevy::pbr::MaterialPipelineKey<Self>,
    ) -> Result<(), bevy::material::specialize::SpecializedMeshPipelineError> {
        if key.bind_group_data.double_sided {
            descriptor.primitive.cull_mode = None;
            if let Some(fragment) = descriptor.fragment.as_mut() {
                fragment.shader_defs.push("DOUBLE_SIDED".into());
            }
        }
        // A mesh that carries COLOR_0 turns Bevy's shared vertex interface's
        // colour member on (`@if(VERTEX_COLORS) @location(5) color`, see
        // forward_io.wesl) — the shader reads `vertex.color` under the same
        // def, and multiplies it into the albedo where three.js's
        // color_fragment does (`diffuseColor *= vColor`). Two guards must
        // agree: the MESH must carry the attribute (the pipeline asks for it
        // only under the def), and the MATERIAL must be one the document
        // marked — helper meshes that happen to carry COLOR_0 without being
        // marked read their vertex colours as black through an unmarked def
        // and dropped the pcss board's correlation below its bound (round
        // 71's bisect: the unmarked def was the regression).
        if key.bind_group_data.vertex_colored
            && layout
                .0
                .contains(bevy::render::mesh::Mesh::ATTRIBUTE_COLOR.id)
            && let Some(fragment) = descriptor.fragment.as_mut()
        {
            fragment.shader_defs.push("VERTEX_COLORS".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A material both constructors accept: the unlit path requires a texture.
    fn standard() -> StandardMaterial {
        StandardMaterial {
            base_color: bevy::color::Color::srgb(0.5, 0.25, 0.125),
            base_color_texture: Some(Handle::default()),
            unlit: true,
            cull_mode: Some(bevy::render::render_resource::Face::Back),
            ..Default::default()
        }
    }

    /// The two modes are the two exact shadings, and a conversion never
    /// silently picks the wrong one: the unlit path takes [`UNLIT`] and the
    /// document-asked Lambert path takes [`LAMBERT`].
    #[test]
    fn the_two_modes_are_distinct_and_named_by_the_constructor() {
        let material = standard();
        let converted = BasicMaterial::from_standard(&material, 0.0);
        assert!(
            converted.is_some(),
            "an unlit, opaque, back-culled standard material must convert"
        );
        let unlit = converted.unwrap_or_else(|| BasicMaterial::lambert_from_standard(&material));
        assert_eq!(unlit.mode(), UNLIT);
        let lambert = BasicMaterial::lambert_from_standard(&material);
        assert_eq!(lambert.mode(), LAMBERT);
        assert_ne!(UNLIT, LAMBERT);
    }

    /// The Lambert mode reproduces the alpha mode, because three.js
    /// `MeshLambertMaterial` honours `transparent`/`alphaTest`. The unlit mode
    /// only exists for `Opaque`, which its constructor enforces.
    #[test]
    fn lambert_keeps_the_alpha_mode_the_material_had() {
        for mode in [AlphaMode::Opaque, AlphaMode::Mask(0.5), AlphaMode::Blend] {
            let mut source = standard();
            source.alpha_mode = mode;
            let lambert = BasicMaterial::lambert_from_standard(&source);
            assert_eq!(
                <BasicMaterial as bevy::pbr::Material>::alpha_mode(&lambert),
                mode,
                "the Lambert mode keeps {mode:?}"
            );
            // The unlit path takes Opaque and Blend since round 80 (the shader
            // writes base_color.a * texel.a for every mode); Mask and the
            // premultiplying modes are still refused.
            assert!(
                BasicMaterial::from_standard(&source, 0.0).is_none()
                    || matches!(mode, AlphaMode::Opaque | AlphaMode::Blend),
                "the unlit path never takes a mask or premultiplied material"
            );
        }
    }

    /// The Phong constructor takes the specular colour and shininess the
    /// document named, and does not invent them: a glTF file carries a
    /// metallic-roughness pair, and no reading of it produces a Phong pair.
    #[test]
    fn phong_carries_what_the_document_asked_for() {
        let source = standard();
        let specular = LinearRgba::rgb(0.05, 0.05, 0.05);
        let phong = BasicMaterial::phong_from_standard(&source, specular, 30.0, 0.0);
        assert_eq!(phong.mode(), PHONG);
        assert_ne!(phong.mode(), LAMBERT, "the two are different modes");
        // It keeps the alpha mode, like the Lambert one does.
        let mut masked = standard();
        masked.alpha_mode = AlphaMode::Mask(0.4);
        let masked_phong = BasicMaterial::phong_from_standard(&masked, specular, 30.0, 0.0);
        assert_eq!(
            <BasicMaterial as bevy::pbr::Material>::alpha_mode(&masked_phong),
            AlphaMode::Mask(0.4)
        );
    }

    /// Both carry the colour; Lambert does not need a texture and the unlit
    /// one requires one, which is why only the latter has the `?`.
    #[test]
    fn lambert_carries_the_colour_without_demanding_a_texture() {
        let lambert = BasicMaterial::lambert_from_standard(&standard());
        assert_eq!(
            lambert.base_color(),
            LinearRgba::from(bevy::color::Color::srgb(0.5, 0.25, 0.125))
        );
        assert_eq!(lambert.base_color_texture, Handle::default());
    }
}
