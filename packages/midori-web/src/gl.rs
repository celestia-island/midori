//! The GL calls one frame makes, against whatever draws them.
//!
//! A trait, not `WebGLOps` directly: the renderer's tests drive a recorder
//! that keeps every call, so "the frame linked a program, bound a VAO and
//! drew 36 indices" is a check, not a hope. The WIT platform implements it
//! in `lib.rs`; a unit test implements it in a `Vec`.

#![forbid(unsafe_code)]

/// A GL constant this renderer names, with its WebGL value. The numbers are
/// the registry's (the same ones `tairitsu_vdom::platform::webgl::gl` holds);
/// spelled here so the trait stays free of that crate for the tests.
#[allow(missing_docs)] // each constant is its own name
pub mod consts {
    pub const TRIANGLES: u32 = 0x0004;
    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const FLOAT: u32 = 0x1406;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const DEPTH_TEST: u32 = 0x0B71;
    pub const CULL_FACE: u32 = 0x0B44;
    pub const BACK: u32 = 0x0405;
    pub const LESS: u32 = 0x0201;
    pub const COLOR_BUFFER_BIT: u32 = 0x4000;
    pub const DEPTH_BUFFER_BIT: u32 = 0x0100;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const COMPILE_STATUS: u32 = 0x8B81;
    pub const LINK_STATUS: u32 = 0x8B82;
    // -- textures: the five sampler slots this program reads (units 0..=4).
    pub const TEXTURE_2D: u32 = 0x0DE1;
    /// `TEXTURE0` — the registry value `activeTexture` takes, not the unit
    /// index: the WIT op hands its argument straight to GL. The other four
    /// units are `TEXTURE0 + n` (`texture_unit`).
    pub const TEXTURE0: u32 = 0x84C0;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;
    pub const NEAREST: u32 = 0x2600;
    pub const LINEAR: u32 = 0x2601;
    pub const NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
    pub const LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
    pub const NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
    pub const LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
    pub const CLAMP_TO_EDGE: u32 = 0x812F;
    pub const REPEAT: u32 = 0x2901;
    pub const RGBA: u32 = 0x1908;
    pub const RGBA8: u32 = 0x8058;
    /// `SRGB8_ALPHA8` — an RGBA8 storage the sampler decodes from sRGB to
    /// linear. WebGL 2 lists it for `texImage2D` with format RGBA and type
    /// UNSIGNED_BYTE, and it is both colour-renderable and texture-filterable
    /// (a generateMipmap precondition; SRGB8 alone is not), so the mip chain
    /// is legal and is filtered in linear space.
    pub const SRGB8_ALPHA8: u32 = 0x8C43;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
/// An object the host minted (a shader, a program, a buffer, a VAO, a location).
pub struct Handle(pub u64);

impl Handle {
    /// The host's "no object": the bind ops read it as a detach.
    pub const NONE: Handle = Handle(0);
}

/// The first attribute location a morph delta takes: `a_morph0..3` sit at
/// `MORPH_LOCATION + 0..` `MORPH_LOCATION + MAX_MORPH`, after position (0)
/// and normal (1). `glsl::VERTEX` spells the same numbers in its layout
/// qualifiers, and the glsl tests read this constant to cross-check them —
/// a VAO that bound a delta where the shader reads another one would move
/// the wrong vertices by the right weights.
pub const MORPH_LOCATION: u32 = 2;

/// The attribute location of a skin's four joint indices (`a_joints0`) and of
/// its four weights (`a_weights0`): the two slots right after the morph deltas,
/// 6 and 7. A WebGL 2 context guarantees sixteen attribute slots; the slot
/// above this pair is the texture coordinates at 8 (`UV_LOCATION`), and the
/// seven above that (9..=15) are tangents and colours this crate does not read
/// yet.
pub const JOINTS_LOCATION: u32 = MORPH_LOCATION + crate::gltf::MAX_MORPH as u32;
/// The attribute location of a skin's four weights (`a_weights0`).
pub const WEIGHTS_LOCATION: u32 = JOINTS_LOCATION + 1;

/// The attribute location of `a_uv0`, the base-colour texture's coordinates:
/// `WEIGHTS_LOCATION + 1`, which is 8: position 0, normal 1, the four morph
/// deltas 2..=5, the joint indices 6 and the weights 7 are all below it. The
/// shader spells it in a layout qualifier and the glsl tests read this constant
/// to cross-check them, exactly as they do for the morph and skin slots. A
/// WebGL 2 context guarantees sixteen attribute slots, so seven (9..=15) remain
/// for tangents and colours.
pub const UV_LOCATION: u32 = WEIGHTS_LOCATION + 1;

/// The texture unit of the base-colour sampler, which every draw has bound
/// since the first texture slice; the four PBR slots take the next four units
/// in order. WebGL 2 guarantees sixteen fragment texture units (OpenGL ES 3.0
/// §6.2, `MAX_TEXTURE_IMAGE_UNITS` ≥ 16), so five are inside the budget.
pub const BASE_COLOR_UNIT: u32 = 0;
/// Unit 1: `metallicRoughnessTexture` — linear data (G roughness, B metallic).
pub const METALLIC_ROUGHNESS_UNIT: u32 = BASE_COLOR_UNIT + 1;
/// Unit 2: `normalTexture` — linear tangent-space normals.
pub const NORMAL_UNIT: u32 = METALLIC_ROUGHNESS_UNIT + 1;
/// Unit 3: `occlusionTexture` — linear, R channel.
pub const OCCLUSION_UNIT: u32 = NORMAL_UNIT + 1;
/// Unit 4: `emissiveTexture` — sRGB.
pub const EMISSIVE_UNIT: u32 = OCCLUSION_UNIT + 1;

/// `TEXTURE0 + unit`: the registry value `activeTexture` takes for a unit.
pub const fn texture_unit(unit: u32) -> u32 {
    consts::TEXTURE0 + unit
}

/// One `vertexAttribPointer` call's arguments: the location the shader reads,
/// how many components a vertex has there, whether they are normalised (never
/// here), and the stride and byte offset into the bound buffer.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct VertexAttrib {
    pub(crate) location: u32,
    pub(crate) size: u32,
    pub(crate) normalized: bool,
    pub(crate) stride: u32,
    pub(crate) offset: u32,
}

#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
impl VertexAttrib {
    const fn new(location: u32, size: u32, stride: u32) -> VertexAttrib {
        VertexAttrib {
            location,
            size,
            normalized: false,
            stride,
            offset: 0,
        }
    }
}

// The one attribute table both `host::wit` (which passes these numbers to the
// platform's `webgl_vertex_attrib_pointer`) and the recorder (which logs them
// for the tests) read. A test that pins a slot therefore pins the numbers the
// host gives GL, not a copy typed into the test.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const POSITION_ATTRIB: VertexAttrib = VertexAttrib::new(0, 3, 12);
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const NORMAL_ATTRIB: VertexAttrib = VertexAttrib::new(1, 3, 12);
/// `a_morph{slot}`: three `f32` at `MORPH_LOCATION + slot`.
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const fn morph_attrib(slot: u32) -> VertexAttrib {
    VertexAttrib::new(MORPH_LOCATION + slot, 3, 12)
}
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const JOINTS_ATTRIB: VertexAttrib = VertexAttrib::new(JOINTS_LOCATION, 4, 16);
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const WEIGHTS_ATTRIB: VertexAttrib = VertexAttrib::new(WEIGHTS_LOCATION, 4, 16);
#[cfg_attr(not(target_family = "wasm"), allow(dead_code))]
pub(crate) const UV_ATTRIB: VertexAttrib = VertexAttrib::new(UV_LOCATION, 2, 8);

/// What the renderer needs from a GL context. One method per WIT op it calls,
/// with the handle types this crate owns.
#[allow(missing_docs)] // one line per WIT op; the trait doc says what each is
pub trait Gl {
    fn shader(&self, kind: u32, source: &str) -> Result<Handle, String>;
    fn program(&self, vertex: Handle, fragment: Handle) -> Result<Handle, String>;
    fn uniform_location(&self, program: Handle, name: &str) -> Option<Handle>;
    fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle;
    /// Build the VAO: position at 0, normal at 1, each morph delta at
    /// `MORPH_LOCATION + its slot`, the joint indices at `JOINTS_LOCATION` and
    /// the weights at `WEIGHTS_LOCATION` when the mesh carries a skin, and the
    /// texture coordinates at `UV_LOCATION` when it carries `TEXCOORD_0`. A slot
    /// the mesh does not have is left disabled, and GL's default for a
    /// DISABLED attribute is the constant `(0, 0, 0, 1)` for every slot — so
    /// a disabled `a_joints0` reads `(0,0,0,1)` and its `.w` names joint **1**
    /// while a disabled `a_weights0` weighs `.w` at 1. `draw_frame` therefore
    /// uploads the identity in EVERY `u_joints` slot, not just the first: the
    /// slot a skinless draw happens to name is then the identity whatever it
    /// is, and no stale matrix from an earlier draw is reachable. The same
    /// default makes a disabled `a_uv0` read `(0,0,0,1)`, i.e. the coordinate
    /// `(0,0)` — harmless because a mesh with no coordinates has no texture to
    /// sample either (the reader refuses that pairing), so every draw of it
    /// samples the 1×1 white fallback, which is white at every coordinate.
    fn vertex_array(
        &self,
        positions: Handle,
        normals: Handle,
        indices: Handle,
        morphs: &[Handle],
        skin: Option<(Handle, Handle)>,
        uv: Option<Handle>,
    ) -> Handle;
    /// `createTexture()`.
    fn create_texture(&self) -> Handle;
    /// `activeTexture(unit)`, where `unit` is a `TEXTURE0 + n` constant — the
    /// registry value, not the index: the WIT op hands it to `gl.activeTexture`
    /// unchanged, and the host would get `activeTexture(0)` (an `INVALID_ENUM`)
    /// from a unit index.
    fn active_texture(&self, unit: u32);
    /// `bindTexture(target, texture)`.
    fn bind_texture(&self, target: u32, texture: Handle);
    /// `texImage2D(target, level, internalformat, width, height, border, format,
    /// type, pixels)`. `pixels` is RGBA8 in row-major order for the one call
    /// this crate makes.
    #[allow(clippy::too_many_arguments)]
    fn tex_image_2d(
        &self,
        target: u32,
        level: i32,
        internal_format: i32,
        width: i32,
        height: i32,
        border: i32,
        format: i32,
        kind: u32,
        pixels: &[u8],
    );
    /// `texParameteri(target, pname, param)`.
    fn tex_parameter_i(&self, target: u32, pname: u32, param: i32);
    /// `generateMipmap(target)`.
    fn generate_mipmap(&self, target: u32);
    fn clear(&self, color: [f32; 4]);
    fn use_program(&self, program: Handle);
    fn bind_vertex_array(&self, array: Handle);
    fn uniform_matrix(&self, location: Handle, columns: &[f32; 16]);
    fn uniform_4f(&self, location: Handle, v: [f32; 4]);
    fn uniform_3f(&self, location: Handle, v: [f32; 3]);
    fn uniform_1f(&self, location: Handle, x: f32);
    fn uniform_1i(&self, location: Handle, x: i32);
    fn draw_elements(&self, count: usize, index_type: u32);
    /// The centre pixel, read in the same task as the last draw (the drawing
    /// buffer is not preserved, so this is the only moment a read sees it).
    fn read_center_pixel(&self, width: u32, height: u32) -> [u8; 4];
}

/// A texture uploaded once: RGBA8 texels, the sampler's parameters applied, and
/// whether a mip chain was generated. Colour slots (the base colour and the
/// emissive map) use `SRGB8_ALPHA8`, so the sampler hands the fragment stage
/// linear values; data slots (metallic-roughness, normal, occlusion) keep plain
/// `RGBA8`, because their bytes are linear numbers and decoding them as sRGB
/// would draw the data too dark.
#[allow(missing_docs)] // a field or variant is its own name
pub struct TextureOnGpu {
    pub handle: Handle,
    pub width: u32,
    pub height: u32,
    /// True for the 1×1 white fallback a mesh with no base-colour texture
    /// carries; false when the bytes came from the file. `boot` publishes this
    /// distinction as `data-texture`.
    pub fallback: bool,
    /// Whether `generateMipmap` ran, i.e. whether the min filter samples a mip
    /// level (a texture whose min filter is a mipmap one and that has no mip
    /// chain is incomplete in GL and samples black).
    pub mipmapped: bool,
}

impl TextureOnGpu {
    /// The 1×1 opaque white texture a mesh with no base-colour texture binds to
    /// unit 0: clamp wrapping, LINEAR both ways, no mip chain. White at every
    /// coordinate is what lets the one program sample a `sampler2D`
    /// unconditionally — no branch, no condition uniform — while an untextured
    /// draw still gets its document colour through `u_base_color_factor`.
    ///
    /// It goes through the same sRGB internal format the file's textures do:
    /// the slot is the base-colour sampler, and 255 is 1.0 in either transfer,
    /// so the fallback and a file's texture cannot disagree about what the
    /// sampler means.
    pub fn white(gl: &dyn Gl) -> TextureOnGpu {
        let mut texture = TextureOnGpu::upload_rgba(
            gl,
            1,
            1,
            &[255, 255, 255, 255],
            crate::gltf::Sampler {
                wrap_s: crate::gltf::Wrap::ClampToEdge,
                wrap_t: crate::gltf::Wrap::ClampToEdge,
                min_filter: crate::gltf::MinFilter::Linear,
                mag_filter: crate::gltf::Filter::Linear,
            },
            true,
        );
        texture.fallback = true;
        texture
    }

    /// The 1×1 opaque white texture the linear data slots bind when the file
    /// fills none: clamp wrapping, LINEAR both ways, no mip chain, plain
    /// `RGBA8`.
    ///
    /// White is the neutral texel for every one of them and is what lets the
    /// shader sample unconditionally: the metallic-roughness map's G/B are
    /// multiplied by the factors (1 × factor = factor), the occlusion map's R
    /// scales nothing (1 is no occlusion), and the emissive map multiplies a
    /// factor that defaults to black. The normal slot binds it too, but its
    /// `u_has_normal_texture` flag keeps it unsampled — an 8-bit texel cannot
    /// encode an exact flat (0,0,1) tangent normal, so that branch is the only
    /// way an untextured surface's normal stays exactly the vertex normal.
    pub fn white_linear(gl: &dyn Gl) -> TextureOnGpu {
        let mut texture = TextureOnGpu::upload_rgba(
            gl,
            1,
            1,
            &[255, 255, 255, 255],
            crate::gltf::Sampler {
                wrap_s: crate::gltf::Wrap::ClampToEdge,
                wrap_t: crate::gltf::Wrap::ClampToEdge,
                min_filter: crate::gltf::MinFilter::Linear,
                mag_filter: crate::gltf::Filter::Linear,
            },
            false,
        );
        texture.fallback = true;
        texture
    }

    /// Upload a decoded base-colour texture: one `texImage2D` of RGBA8 bytes at
    /// level 0 with an `SRGB8_ALPHA8` internal format, its four `texParameteri`
    /// values, and `generateMipmap` when the min filter asks for a mip chain.
    ///
    /// The internal format is what makes a glTF base-colour texture correct:
    /// the specification says its texels are sRGB-encoded and shading happens
    /// in linear space, and WebGL 2's `SRGB8_ALPHA8` converts them when the
    /// sampler reads — filtering and mipmap generation included, in linear
    /// space (OpenGL ES 3.0 §3.8.16, which WebGL 2 references: reads are
    /// converted to linear before "mipmapping, anisotropy, linear
    /// interpolation", and the format is colour-renderable and
    /// texture-filterable, so `generateMipmap` is legal where `SRGB8` without
    /// alpha is not). Uploading the bytes as `RGBA8` would read sRGB bytes as
    /// linear and draw the surface too light — the "textures read linear" half
    /// of this slice.
    pub fn upload(gl: &dyn Gl, texture: &crate::gltf::Texture) -> TextureOnGpu {
        TextureOnGpu::upload_rgba(
            gl,
            texture.width,
            texture.height,
            &texture.pixels,
            texture.sampler,
            true,
        )
    }

    /// Upload a decoded linear data texture (metallic-roughness, normal,
    /// occlusion): the same call as [`TextureOnGpu::upload`] with the plain
    /// `RGBA8` internal format, because glTF stores those maps as numbers, not
    /// colours, and an sRGB decode would change them.
    pub fn upload_linear(gl: &dyn Gl, texture: &crate::gltf::Texture) -> TextureOnGpu {
        TextureOnGpu::upload_rgba(
            gl,
            texture.width,
            texture.height,
            &texture.pixels,
            texture.sampler,
            false,
        )
    }

    fn upload_rgba(
        gl: &dyn Gl,
        width: u32,
        height: u32,
        pixels: &[u8],
        sampler: crate::gltf::Sampler,
        srgb: bool,
    ) -> TextureOnGpu {
        // The texture is bound to unit 0 while its parameters are set:
        // `texParameteri` and `generateMipmap` both act on the texture bound to
        // the ACTIVE unit, and every draw re-binds every slot to its own unit,
        // so an upload's choice of unit cannot leak into a frame.
        gl.active_texture(consts::TEXTURE0);
        let handle = gl.create_texture();
        gl.bind_texture(consts::TEXTURE_2D, handle);
        // The colour slots are sRGB; the data slots (metallic-roughness,
        // normal, occlusion) pass `false` and keep the plain RGBA8 format,
        // because their bytes are already linear data.
        let internal_format = if srgb {
            consts::SRGB8_ALPHA8
        } else {
            consts::RGBA8
        };
        gl.tex_image_2d(
            consts::TEXTURE_2D,
            0,
            internal_format as i32,
            width as i32,
            height as i32,
            0,
            consts::RGBA as i32,
            consts::UNSIGNED_BYTE,
            pixels,
        );
        let wrap = |wrap: crate::gltf::Wrap| match wrap {
            crate::gltf::Wrap::Repeat => consts::REPEAT,
            crate::gltf::Wrap::ClampToEdge => consts::CLAMP_TO_EDGE,
        };
        gl.tex_parameter_i(
            consts::TEXTURE_2D,
            consts::TEXTURE_WRAP_S,
            wrap(sampler.wrap_s) as i32,
        );
        gl.tex_parameter_i(
            consts::TEXTURE_2D,
            consts::TEXTURE_WRAP_T,
            wrap(sampler.wrap_t) as i32,
        );
        gl.tex_parameter_i(
            consts::TEXTURE_2D,
            consts::TEXTURE_MIN_FILTER,
            min_filter_of(sampler.min_filter) as i32,
        );
        gl.tex_parameter_i(
            consts::TEXTURE_2D,
            consts::TEXTURE_MAG_FILTER,
            mag_filter_of(sampler.mag_filter) as i32,
        );
        let mipmapped = sampler.min_filter.mipmapped();
        if mipmapped {
            gl.generate_mipmap(consts::TEXTURE_2D);
        }
        TextureOnGpu {
            handle,
            width,
            height,
            fallback: false,
            mipmapped,
        }
    }
}

fn mag_filter_of(filter: crate::gltf::Filter) -> u32 {
    match filter {
        crate::gltf::Filter::Nearest => consts::NEAREST,
        crate::gltf::Filter::Linear => consts::LINEAR,
    }
}

fn min_filter_of(filter: crate::gltf::MinFilter) -> u32 {
    match filter {
        crate::gltf::MinFilter::Nearest => consts::NEAREST,
        crate::gltf::MinFilter::Linear => consts::LINEAR,
        crate::gltf::MinFilter::NearestMipmapNearest => consts::NEAREST_MIPMAP_NEAREST,
        crate::gltf::MinFilter::LinearMipmapNearest => consts::LINEAR_MIPMAP_NEAREST,
        crate::gltf::MinFilter::NearestMipmapLinear => consts::NEAREST_MIPMAP_LINEAR,
        crate::gltf::MinFilter::LinearMipmapLinear => consts::LINEAR_MIPMAP_LINEAR,
    }
}

/// Everything [`MeshOnGpu::upload`] needs to know about a material: the five
/// sampler slots — each `None` uploads that slot's 1×1 fallback — and the
/// factors that multiply them.
///
/// The base-colour and emissive textures are sRGB (glTF's colour slots); the
/// metallic-roughness, normal and occlusion maps are linear data and keep
/// plain `RGBA8`. `Default` is the material-less case: no texture, no factors,
/// white fallbacks and no emission — the cube the component is built with.
#[allow(missing_docs)] // a field is its own name
#[derive(Default)]
pub struct MeshMaterial<'a> {
    pub texture: Option<&'a crate::gltf::Texture>,
    pub base_color_factor: Option<[f32; 4]>,
    pub metallic_roughness: Option<&'a crate::gltf::MetallicRoughness>,
    pub normal_texture: Option<&'a crate::gltf::NormalTexture>,
    pub occlusion_texture: Option<&'a crate::gltf::OcclusionTexture>,
    pub emissive_texture: Option<&'a crate::gltf::Texture>,
    pub emissive_factor: [f32; 3],
}

/// A mesh uploaded once and drawn many times.
#[allow(missing_docs)] // a field or variant is its own name
pub struct MeshOnGpu {
    pub vertex_array: Handle,
    pub index_count: usize,
    pub index_type: u32,
    /// How many morph targets the VAO binds: the mesh's first `MAX_MORPH`.
    pub morph_count: usize,
    /// The base-colour texture this mesh's draws sample on unit 0: the file's
    /// own, or the 1×1 white fallback when it names none.
    pub texture: TextureOnGpu,
    /// The linear `baseColorFactor` the file's material starts a draw from, or
    /// `None` when the primitive's material names neither a `baseColorTexture`
    /// nor a `baseColorFactor`. `draw_frame` uses `Some` in place of the
    /// document's `color` for every draw of this mesh — the file's material is
    /// what the native renderer draws for `native = true` (midori-model's
    /// `ModelConfig::native` keeps the file's materials, and only a dressed or
    /// flat model takes `ModelTint` from the document); this component has no
    /// flat-colour switch, so a file's material wins when the file carries one,
    /// and a material-less file keeps the document's `color`.
    pub base_color_factor: Option<[f32; 4]>,
    /// The file's `[metallic, roughness]` factors, or `None` when the material
    /// names no `metallicRoughnessTexture` and writes neither factor — where a
    /// draw keeps the document's `metallic`/`roughness` channels, the values a
    /// material-less file (the cube) has always drawn with. `Some` carries
    /// glTF's 1.0 default for whichever factor the file left out.
    pub metallic_roughness: Option<[f32; 2]>,
    /// The metallic-roughness texture on unit 1: the file's (linear) or the
    /// 1×1 white fallback, whose G/B are 1.0 — the product of the shader is
    /// factor × 1 = factor, which is glTF's "no texture" answer.
    pub metallic_roughness_texture: TextureOnGpu,
    /// The normal map on unit 2: the file's (linear) or a 1×1 fallback that
    /// `u_has_normal_texture` keeps unsampled.
    pub normal_texture: TextureOnGpu,
    /// The normal map's `scale`, glTF's default 1.0.
    pub normal_scale: f32,
    /// The occlusion map on unit 3: the file's (linear) or a 1×1 white
    /// fallback — R = 1.0 is no occlusion.
    pub occlusion_texture: TextureOnGpu,
    /// The occlusion map's `strength`, glTF's default 1.0.
    pub occlusion_strength: f32,
    /// The emissive map on unit 4: the file's (sRGB) or a 1×1 white fallback,
    /// which multiplies the factor to itself (and the default factor is zero).
    pub emissive_texture: TextureOnGpu,
    /// The linear `emissiveFactor`, glTF's default `[0,0,0]`.
    pub emissive_factor: [f32; 3],
    /// Every buffer the VAO reads: position, normal, indices, the morph deltas,
    /// the skin's two when present, and the UV pair when present.
    _buffers: Vec<Handle>,
}

impl MeshOnGpu {
    /// Upload a mesh once: two vertex buffers, one buffer per morph target
    /// (at most `MAX_MORPH`; `read_mesh` refuses more by name, so a longer
    /// list can only be a hand-built `Mesh`, and the shader has no slot for
    /// it), an index buffer, the skin's and UV attributes when the mesh carries
    /// them, and a VAO binding them. `material` carries the five sampler slots
    /// — each `None` uploads that slot's 1×1 fallback, so every sampler is
    /// always complete — and the factors a draw uploads with them.
    pub fn upload(gl: &dyn Gl, mesh: &crate::Mesh, material: &MeshMaterial<'_>) -> MeshOnGpu {
        let positions: Vec<f32> = mesh
            .positions
            .iter()
            .flat_map(|p| p.iter().copied())
            .collect();
        let normals: Vec<f32> = mesh
            .normals
            .iter()
            .flat_map(|p| p.iter().copied())
            .collect();
        let position_bytes: Vec<u8> = positions.iter().flat_map(|f| f.to_ne_bytes()).collect();
        let normal_bytes: Vec<u8> = normals.iter().flat_map(|f| f.to_ne_bytes()).collect();
        let (index_bytes, index_type): (Vec<u8>, u32) =
            if mesh.indices.iter().all(|&i| i <= u16::MAX as u32) {
                (
                    mesh.indices
                        .iter()
                        .flat_map(|i| (*i as u16).to_ne_bytes())
                        .collect(),
                    consts::UNSIGNED_SHORT,
                )
            } else {
                (
                    mesh.indices.iter().flat_map(|i| i.to_ne_bytes()).collect(),
                    consts::UNSIGNED_INT,
                )
            };
        let p = gl.buffer(consts::ARRAY_BUFFER, &position_bytes, consts::STATIC_DRAW);
        let n = gl.buffer(consts::ARRAY_BUFFER, &normal_bytes, consts::STATIC_DRAW);
        let i = gl.buffer(
            consts::ELEMENT_ARRAY_BUFFER,
            &index_bytes,
            consts::STATIC_DRAW,
        );
        // One buffer per target, each the target's POSITION deltas in the
        // base mesh's vertex order (the reader refused any other length).
        let morphs: Vec<Handle> = mesh
            .morph_targets
            .iter()
            .take(crate::gltf::MAX_MORPH)
            .map(|target| {
                let bytes: Vec<u8> = target
                    .positions
                    .iter()
                    .flatten()
                    .flat_map(|f| f.to_ne_bytes())
                    .collect();
                gl.buffer(consts::ARRAY_BUFFER, &bytes, consts::STATIC_DRAW)
            })
            .collect();
        let morph_count = morphs.len();
        // The skin's two vertex buffers, when the mesh carries one. The joint
        // indices are widened to `f32` here: the shader declares `a_joints0` as
        // `vec4` and rounds, because the WIT interface's one vertex-attribute
        // op is the floating-point `vertexAttribPointer` (there is no
        // `vertexAttribIPointer` for an integer attribute), and every index a
        // `u16` can hold is exact in `f32`.
        let skin = if mesh.joints.len() == mesh.weights.len() && !mesh.joints.is_empty() {
            let joint_bytes: Vec<u8> = mesh
                .joints
                .iter()
                .flatten()
                .flat_map(|index| f32::from(*index).to_ne_bytes())
                .collect();
            let weight_bytes: Vec<u8> = mesh
                .weights
                .iter()
                .flatten()
                .flat_map(|weight| weight.to_ne_bytes())
                .collect();
            let joints = gl.buffer(consts::ARRAY_BUFFER, &joint_bytes, consts::STATIC_DRAW);
            let weights = gl.buffer(consts::ARRAY_BUFFER, &weight_bytes, consts::STATIC_DRAW);
            Some((joints, weights))
        } else {
            None
        };
        // TEXCOORD_0: two f32 a vertex, bound at `UV_LOCATION` when the mesh
        // carries the attribute. A mesh with none leaves it disabled; GL then
        // reads `(0,0,0,1)` for the slot, i.e. the coordinate `(0,0)`, which is
        // harmless because such a mesh has no texture either.
        let uv = if mesh.uvs.is_empty() {
            None
        } else {
            let bytes: Vec<u8> = mesh
                .uvs
                .iter()
                .flatten()
                .flat_map(|coordinate| coordinate.to_ne_bytes())
                .collect();
            Some(gl.buffer(consts::ARRAY_BUFFER, &bytes, consts::STATIC_DRAW))
        };
        let vertex_array = gl.vertex_array(p, n, i, &morphs, skin, uv);
        // The textures in slot order — base colour (unit 0), then the four PBR
        // slots — so the upload log is the unit order and a test that counts
        // them reads the same sequence the draws bind.
        let texture = match material.texture {
            Some(texture) => TextureOnGpu::upload(gl, texture),
            None => TextureOnGpu::white(gl),
        };
        let metallic_roughness_texture = match material
            .metallic_roughness
            .and_then(|metallic_roughness| metallic_roughness.texture.as_ref())
        {
            Some(texture) => TextureOnGpu::upload_linear(gl, texture),
            None => TextureOnGpu::white_linear(gl),
        };
        let normal_texture = match material.normal_texture {
            Some(normal) => TextureOnGpu::upload_linear(gl, &normal.texture),
            None => TextureOnGpu::white_linear(gl),
        };
        let occlusion_texture = match material.occlusion_texture {
            Some(occlusion) => TextureOnGpu::upload_linear(gl, &occlusion.texture),
            None => TextureOnGpu::white_linear(gl),
        };
        let emissive_texture = match material.emissive_texture {
            Some(texture) => TextureOnGpu::upload(gl, texture),
            None => TextureOnGpu::white(gl),
        };
        let metallic_roughness = material.metallic_roughness.map(|metallic_roughness| {
            [
                metallic_roughness.metallic_factor,
                metallic_roughness.roughness_factor,
            ]
        });
        let mut buffers = vec![p, n, i];
        buffers.extend(morphs);
        if let Some((joints, weights)) = skin {
            buffers.push(joints);
            buffers.push(weights);
        }
        if let Some(uv) = uv {
            buffers.push(uv);
        }
        MeshOnGpu {
            vertex_array,
            index_count: mesh.indices.len(),
            index_type,
            morph_count,
            texture,
            base_color_factor: material.base_color_factor,
            metallic_roughness,
            metallic_roughness_texture,
            normal_texture,
            normal_scale: material
                .normal_texture
                .map(|normal| normal.scale)
                .unwrap_or(1.0),
            occlusion_texture,
            occlusion_strength: material
                .occlusion_texture
                .map(|occlusion| occlusion.strength)
                .unwrap_or(1.0),
            emissive_texture,
            emissive_factor: material.emissive_factor,
            _buffers: buffers,
        }
    }
}

/// The one program, with its uniform locations found once.
#[allow(missing_docs)] // a field or variant is its own name
pub struct Program {
    pub handle: Handle,
    pub model: Handle,
    pub view_projection: Handle,
    /// `u_base_color_factor`: the draw's linear RGBA base colour — the file
    /// material's `baseColorFactor` when the mesh carries one, otherwise the
    /// vec4 the document's `color` gives the draw.
    pub base_color_factor: Handle,
    /// `u_base_color`: the `sampler2D` on texture unit 0 every draw binds.
    pub base_color: Handle,
    /// `u_metallic`: the per-draw metallic factor — the file's
    /// `metallicFactor` when the mesh carries one, otherwise the document's
    /// `metallic` channel. The shader multiplies it by the metallic-roughness
    /// texture's B channel (1.0 on the fallback, so the factor stands alone).
    pub metallic: Handle,
    /// `u_roughness`: the per-draw roughness factor, the same rule on the G
    /// channel.
    pub roughness: Handle,
    /// `u_metallic_roughness_texture`: the linear `sampler2D` on unit 1.
    pub metallic_roughness_texture: Handle,
    /// `u_normal_texture`: the linear normal map on unit 2.
    pub normal_texture: Handle,
    /// `u_normal_scale`: `normalTexture.scale`.
    pub normal_scale: Handle,
    /// `u_has_normal_texture`: 1 when the mesh carries a normal map, 0 when the
    /// slot is the fallback — the shader then keeps the vertex normal exactly
    /// (an 8-bit texel cannot encode an exact flat tangent normal).
    pub has_normal_texture: Handle,
    /// `u_occlusion_texture`: the linear occlusion map (R channel) on unit 3.
    pub occlusion_texture: Handle,
    /// `u_occlusion_strength`: `occlusionTexture.strength`.
    pub occlusion_strength: Handle,
    /// `u_emissive_texture`: the sRGB emissive map on unit 4.
    pub emissive_texture: Handle,
    /// `u_emissive_factor`: the linear `emissiveFactor`.
    pub emissive_factor: Handle,
    pub eye: Handle,
    pub ambient: Handle,
    pub sun_direction: Handle,
    pub sun_color: Handle,
    pub sun_intensity: Handle,
    pub has_sun: Handle,
    /// `u_morph[0..MAX_MORPH]`, one location per slot: an array uniform is
    /// addressed element by element in WebGL.
    pub morph: [Handle; crate::gltf::MAX_MORPH],
    /// `u_joints[0..MAX_JOINTS]`, the skin palette, looked up the same way.
    pub joints: [Handle; crate::gltf::MAX_JOINTS],
}

impl Program {
    /// Compile and link the one program, and find its uniform locations.
    pub fn link(gl: &dyn Gl) -> Result<Program, String> {
        let v = gl.shader(consts::VERTEX_SHADER, crate::glsl::VERTEX)?;
        let f = gl.shader(consts::FRAGMENT_SHADER, crate::glsl::FRAGMENT)?;
        let handle = gl.program(v, f)?;
        let at = |name: &str| -> Result<Handle, String> {
            gl.uniform_location(handle, name)
                .ok_or_else(|| format!("the program has no uniform {name}; the shader names it"))
        };
        let mut morph = [Handle::NONE; crate::gltf::MAX_MORPH];
        for (slot, location) in morph.iter_mut().enumerate() {
            *location = at(&format!("u_morph[{slot}]"))?;
        }
        let mut joints = [Handle::NONE; crate::gltf::MAX_JOINTS];
        for (slot, location) in joints.iter_mut().enumerate() {
            *location = at(&format!("u_joints[{slot}]"))?;
        }
        Ok(Program {
            handle,
            model: at("u_model")?,
            view_projection: at("u_view_projection")?,
            base_color_factor: at("u_base_color_factor")?,
            base_color: at("u_base_color")?,
            metallic: at("u_metallic")?,
            roughness: at("u_roughness")?,
            metallic_roughness_texture: at("u_metallic_roughness_texture")?,
            normal_texture: at("u_normal_texture")?,
            normal_scale: at("u_normal_scale")?,
            has_normal_texture: at("u_has_normal_texture")?,
            occlusion_texture: at("u_occlusion_texture")?,
            occlusion_strength: at("u_occlusion_strength")?,
            emissive_texture: at("u_emissive_texture")?,
            emissive_factor: at("u_emissive_factor")?,
            eye: at("u_eye")?,
            ambient: at("u_ambient")?,
            sun_direction: at("u_sun_direction")?,
            sun_color: at("u_sun_color")?,
            sun_intensity: at("u_sun_intensity")?,
            has_sun: at("u_has_sun")?,
            morph,
            joints,
        })
    }
}

/// Draw one frame: clear, bind, set the frame's uniforms once, then each draw.
pub fn draw_frame(
    gl: &dyn Gl,
    program: &Program,
    frame: &crate::scene::Frame,
    meshes: &[(&str, &MeshOnGpu)],
) {
    gl.clear(frame.background);
    gl.use_program(program.handle);
    let view_projection = crate::math::Mat4(frame.projection).mul(&crate::math::Mat4(frame.view));
    gl.uniform_matrix(program.view_projection, &view_projection.to_columns());
    gl.uniform_3f(program.eye, frame.eye);
    gl.uniform_3f(program.ambient, frame.ambient);
    match &frame.sun {
        Some(sun) => {
            gl.uniform_1i(program.has_sun, 1);
            gl.uniform_3f(program.sun_direction, sun.direction);
            gl.uniform_3f(program.sun_color, sun.color);
            gl.uniform_1f(program.sun_intensity, sun.intensity);
        }
        None => gl.uniform_1i(program.has_sun, 0),
    }
    for draw in &frame.draws {
        let Some((_, mesh)) = meshes.iter().find(|(asset, _)| *asset == draw.asset) else {
            continue;
        };
        gl.uniform_matrix(program.model, &crate::math::Mat4(draw.model).to_columns());
        // The base-colour factor: the glb material's own `baseColorFactor` when
        // its primitive names a material with a texture or factor, otherwise
        // the document's `color` (the existing channel). Both are linear:
        // glTF's factor is linear by definition and `scene::frame` already
        // undid the sRGB transfer on the document's `#rrggbb`. The texture's
        // transfer is the GPU's job (`SRGB8_ALPHA8`), so the fragment stage
        // multiplies two linear values.
        let factor = mesh.base_color_factor.unwrap_or(draw.base_color);
        gl.uniform_4f(program.base_color_factor, factor);
        // The metallic and roughness factors: the glb material's own pair when
        // it names a metallic-roughness texture or writes either factor, and
        // the document's `metallic`/`roughness` channels otherwise — the same
        // file-wins-else-document rule the base colour follows. A file that
        // names nothing (the cube) therefore draws with exactly the values it
        // drew with before this slice, and the shader's `factor × texel`
        // against the 1×1 white fallback is the factor itself.
        let [metallic, roughness] = mesh
            .metallic_roughness
            .unwrap_or([draw.metallic, draw.roughness]);
        gl.uniform_1f(program.metallic, metallic);
        gl.uniform_1f(program.roughness, roughness);
        gl.uniform_1f(program.normal_scale, mesh.normal_scale);
        // Not for the default: the sampler is always declared, and the flag is
        // what keeps an untextured surface's normal exactly the vertex normal.
        gl.uniform_1i(
            program.has_normal_texture,
            i32::from(!mesh.normal_texture.fallback),
        );
        gl.uniform_1f(program.occlusion_strength, mesh.occlusion_strength);
        gl.uniform_3f(program.emissive_factor, mesh.emissive_factor);
        gl.bind_vertex_array(mesh.vertex_array);
        // Every draw sets all four morph weights, the ones past the draw's
        // list to an explicit 0. Not for the GL default: the uniform is zero
        // on link, but it is one program for the whole frame, and the
        // uniforms persist from draw to draw — a morph mesh drawn after a
        // plain one would keep the plain one's zeros, but a plain one drawn
        // after a morph mesh would inherit its weights and move by them. A
        // skip "when there is nothing to set" is that bug; four uploads a
        // draw is the price of never writing it.
        for (slot, location) in program.morph.iter().enumerate() {
            gl.uniform_1f(*location, draw.morph.get(slot).copied().unwrap_or(0.0));
        }
        // And every joint slot, the ones past this draw's palette to the
        // identity — for the same reason, one step further: the program is
        // shared by every draw, so a plain mesh drawn after a skinned one would
        // otherwise read the skinned one's joints. A mesh with no skin has
        // `a_joints0` / `a_weights0` disabled, and GL's default for a disabled
        // attribute is `(0,0,0,1)` for EVERY slot — so the joint slot reads
        // (0,0,0,1) and `.w` names joint **1** at weight 1, not joint 0. That
        // is why every slot is uploaded, not only `u_joints[0]`: the identity
        // then covers whichever slot the disabled attribute names, and no
        // stale matrix from an earlier draw is reachable even when a hand-built
        // mesh names a slot its palette has not got.
        for (slot, location) in program.joints.iter().enumerate() {
            let columns = draw
                .joints
                .get(slot)
                .copied()
                .unwrap_or(crate::math::Mat4::IDENTITY.0);
            gl.uniform_matrix(*location, &crate::math::Mat4(columns).to_columns());
        }
        // Every sampler on its own unit (base colour 0, then metallic-roughness
        // 1, normal 2, occlusion 3, emissive 4), and its unit number uploaded in
        // every draw: the program is shared, so a draw that skipped this would
        // sample whatever the previous one left bound (or, before any draw, the
        // incomplete texture — opaque black). Every mesh carries a complete
        // texture for each slot, the file's own or that slot's 1×1 fallback, so
        // the fragment stage has no "is there a texture" branch; the one flag,
        // `u_has_normal_texture`, exists only because an 8-bit texel cannot
        // encode an exact flat tangent normal. The UV slot of a mesh with no
        // TEXCOORD_0 reads GL's disabled-attribute constant `(0,0,0,1)`, i.e.
        // coordinate `(0,0)`, which on a 1×1 fallback is the same texel.
        for (unit, handle, sampler) in [
            (BASE_COLOR_UNIT, mesh.texture.handle, program.base_color),
            (
                METALLIC_ROUGHNESS_UNIT,
                mesh.metallic_roughness_texture.handle,
                program.metallic_roughness_texture,
            ),
            (
                NORMAL_UNIT,
                mesh.normal_texture.handle,
                program.normal_texture,
            ),
            (
                OCCLUSION_UNIT,
                mesh.occlusion_texture.handle,
                program.occlusion_texture,
            ),
            (
                EMISSIVE_UNIT,
                mesh.emissive_texture.handle,
                program.emissive_texture,
            ),
        ] {
            gl.active_texture(texture_unit(unit));
            gl.bind_texture(consts::TEXTURE_2D, handle);
            gl.uniform_1i(sampler, unit as i32);
        }
        gl.draw_elements(mesh.index_count, mesh.index_type);
    }
}

#[cfg(test)]
/// A `Gl` that records every call as text, for the tests.
pub mod recorder {
    use super::*;

    /// Every call, in order, for a test to read back.
    /// Every call as a line of text, in order.
    #[derive(Debug, Default)]
    pub struct Recorder {
        log: std::cell::RefCell<Vec<String>>,
        next: std::cell::Cell<u64>,
    }

    impl Recorder {
        fn push(&self, line: String) {
            self.log.borrow_mut().push(line);
        }

        fn mint(&self) -> Handle {
            let n = self.next.get();
            self.next.set(n + 1);
            // 0 is `Handle::NONE`, which `program` refuses; mints start at 1.
            Handle(n + 1)
        }

        /// Every call so far, in order.
        pub fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }

        /// How many draw calls the log holds.
        pub fn draws(&self) -> usize {
            self.log()
                .iter()
                .filter(|l| l.starts_with("drawElements"))
                .count()
        }
    }

    impl Gl for Recorder {
        fn shader(&self, kind: u32, source: &str) -> Result<Handle, String> {
            if !source.contains("#version 300 es") {
                return Err(format!("shader {kind} has no #version"));
            }
            self.push(format!("shader {kind} {}", source.len()));
            Ok(self.mint())
        }
        fn program(&self, v: Handle, f: Handle) -> Result<Handle, String> {
            if v == Handle::NONE || f == Handle::NONE {
                return Err("a shader handle is none".into());
            }
            self.push(format!("program {v:?} {f:?}"));
            Ok(self.mint())
        }
        fn uniform_location(&self, p: Handle, name: &str) -> Option<Handle> {
            self.push(format!("uniformLocation {p:?} {name}"));
            Some(self.mint())
        }
        fn buffer(&self, target: u32, bytes: &[u8], usage: u32) -> Handle {
            // The length, plus the sum of the SQUARES of the f32s when the
            // bytes are whole floats: a morph buffer that carried the mesh's
            // base positions instead of that target's deltas has the same
            // length and the same plain sum (a symmetric cube sums to zero)
            // but a different sum of squares — which is what the content test
            // watches.
            let squares: f32 = if bytes.len().is_multiple_of(4) {
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_ne_bytes(*c))
                    .map(|v| v * v)
                    .sum()
            } else {
                f32::NAN
            };
            self.push(format!(
                "buffer {target:#x} {} {usage:#x} q={squares:.3}",
                bytes.len()
            ));
            self.mint()
        }
        fn vertex_array(
            &self,
            p: Handle,
            n: Handle,
            i: Handle,
            morphs: &[Handle],
            skin: Option<(Handle, Handle)>,
            uv: Option<Handle>,
        ) -> Handle {
            self.push(format!("vertexArray {p:?} {n:?} {i:?}"));
            // One line per `vertexAttribPointer`: the location the shader
            // reads, the component count, the normalised flag, the stride, the
            // byte offset and the buffer. The numbers come from the same table
            // `host::wit` passes to the platform, so a test pins what the host
            // gives GL.
            let record = |attrib: VertexAttrib, buffer: Handle| {
                self.push(format!(
                    "attrib {} {} {} {} {} {buffer:?}",
                    attrib.location, attrib.size, attrib.normalized, attrib.stride, attrib.offset
                ));
            };
            record(POSITION_ATTRIB, p);
            record(NORMAL_ATTRIB, n);
            for (slot, buffer) in morphs.iter().enumerate() {
                record(morph_attrib(slot as u32), *buffer);
            }
            if let Some((joints, weights)) = skin {
                record(JOINTS_ATTRIB, joints);
                record(WEIGHTS_ATTRIB, weights);
            }
            if let Some(uv) = uv {
                record(UV_ATTRIB, uv);
            }
            self.mint()
        }
        fn create_texture(&self) -> Handle {
            self.push("createTexture".to_owned());
            self.mint()
        }
        fn active_texture(&self, unit: u32) {
            self.push(format!("activeTexture {unit:#x}"));
        }
        fn bind_texture(&self, target: u32, texture: Handle) {
            self.push(format!("bindTexture {target:#x} {texture:?}"));
        }
        #[allow(clippy::too_many_arguments)]
        fn tex_image_2d(
            &self,
            target: u32,
            level: i32,
            internal_format: i32,
            width: i32,
            height: i32,
            border: i32,
            format: i32,
            kind: u32,
            pixels: &[u8],
        ) {
            // The byte count plus the sum of the bytes: a texture uploaded from
            // the wrong image has the same length (two checker images of one
            // size do) but almost never the same sum, and a test that read only
            // the length would call it green.
            let sum: u64 = pixels.iter().map(|byte| u64::from(*byte)).sum();
            self.push(format!(
                "texImage2D {target:#x} level={level} internal={internal_format:#x} {width}x{height} border={border} format={format:#x} kind={kind:#x} len={} sum={sum}",
                pixels.len()
            ));
        }
        fn tex_parameter_i(&self, target: u32, pname: u32, param: i32) {
            self.push(format!("texParameteri {target:#x} {pname:#x} {param}"));
        }
        fn generate_mipmap(&self, target: u32) {
            self.push(format!("generateMipmap {target:#x}"));
        }
        fn clear(&self, color: [f32; 4]) {
            self.push(format!("clear {color:?}"));
        }
        fn use_program(&self, p: Handle) {
            self.push(format!("useProgram {p:?}"));
        }
        fn bind_vertex_array(&self, a: Handle) {
            self.push(format!("bindVertexArray {a:?}"));
        }
        fn uniform_matrix(&self, l: Handle, c: &[f32; 16]) {
            self.push(format!("uniformMatrix {l:?} {:?}", c));
        }
        fn uniform_4f(&self, l: Handle, v: [f32; 4]) {
            self.push(format!("uniform4f {l:?} {v:?}"));
        }
        fn uniform_3f(&self, l: Handle, v: [f32; 3]) {
            self.push(format!("uniform3f {l:?} {v:?}"));
        }
        fn uniform_1f(&self, l: Handle, x: f32) {
            self.push(format!("uniform1f {l:?} {x}"));
        }
        fn uniform_1i(&self, l: Handle, x: i32) {
            self.push(format!("uniform1i {l:?} {x}"));
        }
        fn read_center_pixel(&self, _width: u32, _height: u32) -> [u8; 4] {
            [0; 4]
        }
        fn draw_elements(&self, count: usize, index_type: u32) {
            self.push(format!("drawElements {count} {index_type:#x}"));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::scene;

    fn frame_of(scene: &str) -> crate::scene::Frame {
        let doc = midori_scene::SceneDocument::from_text(scene).unwrap();
        scene::frame(
            &doc,
            0.0,
            &|_| crate::tracks::Pose::STILL,
            &|_| Vec::new(),
            &|_| Vec::new(),
            &|_| crate::math::Mat4::IDENTITY,
        )
    }

    /// The mesh of the repository's morph fixture, read by the real reader.
    fn morph_mesh() -> crate::Mesh {
        crate::gltf::read_mesh(include_bytes!("../../../scenes/anim/morph.glb")).unwrap()
    }

    fn lines_starting(r: &recorder::Recorder, prefix: &str) -> Vec<String> {
        r.log()
            .into_iter()
            .filter(|l| l.starts_with(prefix))
            .collect()
    }

    /// The material a glb model hands the GPU: every slot the reader filled,
    /// and the fallback for the rest. The tests that read one of the committed
    /// fixtures and draw it use this so a slot the reader grew reaches the
    /// upload without a test forgetting it.
    fn material_of(model: &crate::gltf::Model) -> MeshMaterial<'_> {
        MeshMaterial {
            texture: model.texture.as_ref(),
            base_color_factor: model.base_color_factor,
            metallic_roughness: model.metallic_roughness.as_ref(),
            normal_texture: model.normal_texture.as_ref(),
            occlusion_texture: model.occlusion_texture.as_ref(),
            emissive_texture: model.emissive_texture.as_ref(),
            emissive_factor: model.emissive_factor,
        }
    }

    /// The `texParameteri` lines one upload slot set: four lines at `slot * 4`,
    /// because the five uploads run in slot order and each sets wrap S, wrap T,
    /// the min filter and the mag filter.
    fn slot_parameters(r: &recorder::Recorder, slot: usize) -> Vec<String> {
        lines_starting(r, "texParameteri")
            .into_iter()
            .skip(slot * 4)
            .take(4)
            .collect()
    }

    /// One `vertexAttribPointer` line as the recorder writes it: the location,
    /// the component count, `normalized = false`, the stride, `offset = 0`, and
    /// the buffer handle.
    fn attrib_line(location: u32, size: u32, stride: u32, buffer: u64) -> String {
        format!("attrib {location} {size} false {stride} 0 Handle({buffer})")
    }

    /// Every morph weight the log shows uploaded, in order: the `uniform1f`
    /// lines on the program's four `u_morph` locations, as numbers.
    fn morph_uploads(r: &recorder::Recorder, program: &Program) -> Vec<f32> {
        let morph = |l: &str| {
            program
                .morph
                .iter()
                .any(|h| l.starts_with(&format!("uniform1f {h:?} ")))
        };
        r.log()
            .iter()
            .filter(|l| morph(l))
            .map(|l| l.rsplit(' ').next().unwrap().parse::<f32>().unwrap())
            .collect()
    }

    #[test]
    fn a_shader_with_no_version_is_refused() {
        let r = recorder::Recorder::default();
        assert!(r.shader(consts::VERTEX_SHADER, "void main(){}").is_err());
        assert!(
            r.shader(consts::VERTEX_SHADER, "#version 300 es\nvoid main(){}")
                .is_ok()
        );
    }

    #[test]
    fn a_frame_with_one_model_draws_once_and_sets_the_sun() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uvs: vec![],
            indices: vec![0, 1, 2],
            morph_targets: vec![],
            joints: vec![],
            weights: vec![],
        };
        let gpu = MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 1, "one model, one draw");
        // `has_sun` is set to 1: the handle number is the recorder's business.
        assert!(
            r.log()
                .iter()
                .any(|l| l.starts_with("uniform1i") && l.ends_with(" 1")),
            "has_sun=1: {:?}",
            r.log()
        );
        assert!(
            r.log()
                .iter()
                .any(|l| l.starts_with("drawElements 3 0x1403")),
            "three u16 indices"
        );
    }

    // The view-projection the shader receives is projection * view, in that
    // order: the first cut's recorder logged only the matrix's length, so a
    // mutation that dropped the product, or reversed it, kept every test green
    // (the mutation seat measured both). The expected value here is the crate's
    // own maths applied to the same frame, which is a different path than the
    // one `draw_frame` takes to get there.
    #[test]
    fn the_view_projection_is_projection_times_view() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[]);
        let Some(vp_line) = r.log().into_iter().find(|l| l.starts_with("uniformMatrix")) else {
            panic!("no matrix was set: the frame drew nothing");
        };
        let want = crate::math::Mat4(frame.projection)
            .mul(&crate::math::Mat4(frame.view))
            .to_columns();
        assert!(
            vp_line.ends_with(&format!("{:?}", want)),
            "got {vp_line}; want {want:?}"
        );
    }

    #[test]
    fn a_frame_whose_mesh_was_not_uploaded_draws_nothing() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        draw_frame(&r, &program, &frame, &[]);
        assert_eq!(r.draws(), 0);
        assert!(
            r.log().iter().any(|l| l.starts_with("clear")),
            "but it still cleared"
        );
    }

    // The morph buffer carries the target's DELTA, not the mesh's base
    // positions. Both are the same number of bytes, so a length assertion
    // cannot tell them apart — but the recorder also fingerprints the content
    // (the sum of its f32s), and the fixture's two sums are different numbers:
    // the base corners are ±1 (sum 0) and each target's delta is [0, 1, 0] on
    // every vertex (sum 8 for the fixture's eight corners).
    // MUT:morph-buffer-uploads-positions — uploading `mesh.positions` into the
    // target buffers reds this.
    #[test]
    fn a_morph_buffer_carries_the_target_s_delta_not_the_base_positions() {
        let r = recorder::Recorder::default();
        let mesh = morph_mesh();
        MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        let buffers = lines_starting(&r, "buffer");
        // position, normal, indices, tall, wide
        assert_eq!(buffers.len(), 5, "{buffers:?}");
        let delta_sum: f32 = mesh.morph_targets[0]
            .positions
            .iter()
            .flatten()
            .map(|v| v * v)
            .sum();
        let base_sum: f32 = mesh.positions.iter().flatten().map(|v| v * v).sum();
        assert!(
            (delta_sum - base_sum).abs() > 1.0,
            "the two sums of squares differ: {delta_sum} vs {base_sum}"
        );
        assert!(
            buffers[3].ends_with(&format!("q={delta_sum:.3}")),
            "the first morph buffer is the delta ({delta_sum}): {}",
            buffers[3]
        );
        assert!(
            buffers[0].ends_with(&format!("q={base_sum:.3}")),
            "and the position buffer is the mesh's positions ({base_sum}): {}",
            buffers[0]
        );
        // And both buffers are the same size, so the length could not have
        // told them apart: only the content did.
        assert_eq!(
            buffers[0].split_whitespace().nth(2),
            buffers[3].split_whitespace().nth(2),
            "same byte count: {:?} vs {:?}",
            buffers[0],
            buffers[3]
        );
    }

    // A mesh whose indices need u32 is uploaded as u32 and drawn with
    // UNSIGNED_INT, while a mesh that fits u16 keeps the narrow buffer — the
    // reader opened 5125 for `scenes/anim/morph.glb`, and this is the half
    // that decides what the GPU reads.
    #[test]
    fn an_index_above_u16_max_is_uploaded_as_u32_and_drawn_with_it() {
        let r = recorder::Recorder::default();
        let mut wide = morph_mesh();
        wide.indices = vec![0, 1, 70_000];
        let gpu = MeshOnGpu::upload(&r, &wide, &MeshMaterial::default());
        assert_eq!(gpu.index_type, consts::UNSIGNED_INT, "u32 index type");
        assert_eq!(gpu.index_count, 3);
        let buffers = lines_starting(&r, "buffer");
        assert!(
            buffers[2].contains(&format!("{} ", 3 * 4)),
            "three u32 indices are 12 bytes: {}",
            buffers[2]
        );
        // And a mesh that fits stays on the two-byte path.
        let r = recorder::Recorder::default();
        let narrow = morph_mesh();
        assert!(narrow.indices.iter().all(|&i| i <= u16::MAX as u32));
        let gpu = MeshOnGpu::upload(&r, &narrow, &MeshMaterial::default());
        assert_eq!(gpu.index_type, consts::UNSIGNED_SHORT);
        assert!(
            lines_starting(&r, "buffer")[2].contains(&format!("{} ", narrow.indices.len() * 2)),
            "u16 indices are two bytes each"
        );
    }

    // A mesh with two morph targets uploads a buffer per target and binds one
    // attribute slot per target — two of the shader's four — at the locations
    // `MORPH_LOCATION` onwards, each pointing at that target's own buffer
    // (the fourth and fifth the recorder minted: position, normal, indices,
    // then the two deltas).
    //
    // MUT:upload-skips-target-buffers — `take(0)` on the targets reds the
    // buffer count. MUT:vao-skips-morph-slots — passing `&[]` to
    // `vertex_array` reds the attrib lines.
    #[test]
    fn a_mesh_with_two_targets_uploads_two_buffers_and_binds_two_slots() {
        let r = recorder::Recorder::default();
        let mesh = morph_mesh();
        assert_eq!(mesh.morph_targets.len(), 2, "the fixture has two targets");
        let gpu = MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        assert_eq!(gpu.morph_count, 2);
        // position, normal, indices, tall, wide: three buffers would be a
        // mesh whose deltas were never uploaded.
        assert_eq!(
            lines_starting(&r, "buffer").len(),
            5,
            "{:?}",
            lines_starting(&r, "buffer")
        );
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(2, 3, 12, 4),
                attrib_line(3, 3, 12, 5),
            ],
            "position and normal, then two of the four morph slots at 2 and 3"
        );
        // The mesh with no target binds none.
        let plain = crate::Mesh {
            morph_targets: vec![],
            ..morph_mesh()
        };
        let plain_r = recorder::Recorder::default();
        MeshOnGpu::upload(&plain_r, &plain, &MeshMaterial::default());
        assert_eq!(
            lines_starting(&plain_r, "attrib"),
            vec![attrib_line(0, 3, 12, 1), attrib_line(1, 3, 12, 2)],
            "and still only the two"
        );
    }

    // Every draw sets all four weights, the ones past the draw's list to an
    // explicit 0: the one program persists its uniforms from draw to draw, so
    // a plain mesh drawn after a morph mesh would inherit its weights if the
    // plain draw skipped the upload. Two draws of the same mesh, the first
    // with two weights and the second with none.
    //
    // MUT:draw-skips-zero-morph — iterating `draw.morph` alone (no
    // explicit zeros) reds the second draw's four zeros.
    #[test]
    fn every_draw_sets_all_four_morph_uniforms_even_the_zeros() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let gpu = MeshOnGpu::upload(&r, &morph_mesh(), &MeshMaterial::default());
        // Link looks the four locations up by the names the shader spells.
        for slot in 0..crate::gltf::MAX_MORPH {
            assert!(
                r.log().contains(&format!(
                    "uniformLocation {:?} u_morph[{slot}]",
                    program.handle
                )),
                "u_morph[{slot}] is looked up by name"
            );
        }
        let doc = midori_scene::SceneDocument::from_text(
            &std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap(),
        )
        .unwrap();
        let mut frame = scene::frame(
            &doc,
            1.0,
            &|_| crate::tracks::Pose::STILL,
            &|_| vec![0.5, 0.25],
            &|_| Vec::new(),
            &|_| crate::math::Mat4::IDENTITY,
        );
        assert_eq!(frame.draws.len(), 1);
        // The same mesh again, with no morph weights at all.
        let plain = crate::scene::Draw {
            morph: vec![],
            ..frame.draws[0].clone()
        };
        frame.draws.push(plain);
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 2);
        assert_eq!(
            morph_uploads(&r, &program),
            vec![0.5, 0.25, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            "four uploads per draw, the unused slots to an explicit 0"
        );
    }

    // A hand-built mesh with more targets than the shader has slots for binds
    // the first `MAX_MORPH`: the reader refuses such a file by name, so this
    // is the boundary of `upload` itself, pinned rather than left to the
    // `take`.
    #[test]
    fn a_mesh_with_more_targets_than_the_shader_binds_only_four() {
        let r = recorder::Recorder::default();
        let delta = crate::gltf::MorphTarget {
            name: None,
            positions: vec![[0.0, 1.0, 0.0]; 3],
            normals: vec![],
        };
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uvs: vec![],
            indices: vec![0, 1, 2],
            morph_targets: vec![delta; crate::gltf::MAX_MORPH + 2],
            joints: vec![],
            weights: vec![],
        };
        let gpu = MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        assert_eq!(gpu.morph_count, crate::gltf::MAX_MORPH);
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(2, 3, 12, 4),
                attrib_line(3, 3, 12, 5),
                attrib_line(4, 3, 12, 6),
                attrib_line(5, 3, 12, 7),
            ],
            "position, normal and four of the six targets"
        );
        // position, normal, indices and four deltas — not six.
        assert_eq!(
            lines_starting(&r, "buffer").len(),
            3 + crate::gltf::MAX_MORPH
        );
    }

    /// The mesh of the repository's skin fixture, read by the real reader.
    fn skinned_mesh() -> crate::Mesh {
        crate::gltf::read_glb(include_bytes!("../scenes/skin.glb"))
            .unwrap()
            .mesh
    }

    /// Every matrix the log shows uploaded to the program's joint locations, in
    /// order: one block per draw, a column-major 16 floats each.
    fn joint_uploads(r: &recorder::Recorder, program: &Program) -> Vec<[f32; 16]> {
        let joint = |line: &str| {
            program
                .joints
                .iter()
                .any(|handle| line.starts_with(&format!("uniformMatrix {handle:?} ")))
        };
        r.log()
            .iter()
            .filter(|line| joint(line))
            .map(|line| {
                let open = line.find('[').unwrap();
                let close = line.rfind(']').unwrap();
                let values: Vec<f32> = line[open + 1..close]
                    .split(", ")
                    .map(|value| value.parse::<f32>().unwrap())
                    .collect();
                let mut columns = [0.0f32; 16];
                columns.copy_from_slice(&values);
                columns
            })
            .collect()
    }

    // A skinned mesh uploads two more vertex buffers — the joint indices widened
    // to f32 (the host's one attribute op is the floating-point
    // vertexAttribPointer) and the weights — and the VAO enables them at the
    // locations the shader spells. The joint buffer carries INDICES and not
    // weights: the recorder fingerprints each buffer's sum of squares, and the
    // fixture's two are different numbers (the joint slots are 0, 1, 1 and 1,
    // so 3; the weights are 1, 0.5+0.5, 1 and 1, so 3.5).
    //
    // MUT:upload-skips-skin-buffers — None for the skin reds the attrib lines.
    // MUT:upload-swaps-joints-and-weights — passing (weights, joints) reds the
    // two fingerprints.
    #[test]
    fn a_skinned_mesh_uploads_its_two_buffers_at_locations_six_and_seven() {
        let r = recorder::Recorder::default();
        let mesh = skinned_mesh();
        assert_eq!(mesh.joints.len(), mesh.weights.len(), "one row a vertex");
        assert_eq!(mesh.joints.len(), 4);
        MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(JOINTS_LOCATION, 4, 16, 4),
                attrib_line(WEIGHTS_LOCATION, 4, 16, 5),
            ],
            "position and normal, then the two skin slots on their own buffers"
        );
        let buffers = lines_starting(&r, "buffer");
        assert_eq!(
            buffers.len(),
            5,
            "position, normal, indices, joints, weights: {buffers:?}"
        );
        let joint_q: f32 = mesh
            .joints
            .iter()
            .flatten()
            .map(|joint| f32::from(*joint) * f32::from(*joint))
            .sum();
        let weight_q: f32 = mesh.weights.iter().flatten().map(|w| w * w).sum();
        assert!(
            (joint_q - 3.0).abs() < 1e-6,
            "the joint fingerprint: {joint_q}"
        );
        assert!((weight_q - 3.5).abs() < 1e-6, "the weight one: {weight_q}");
        assert!(
            buffers[3].ends_with(&format!("q={joint_q:.3}")),
            "the fourth buffer is the joint indices: {}",
            buffers[3]
        );
        assert!(
            buffers[4].ends_with(&format!("q={weight_q:.3}")),
            "the fifth is the weights: {}",
            buffers[4]
        );
        // And a mesh with no skin binds neither slot (it does bind its morph
        // slots, so this is not a VAO that enabled nothing at all).
        let r = recorder::Recorder::default();
        MeshOnGpu::upload(&r, &morph_mesh(), &MeshMaterial::default());
        let attribs = lines_starting(&r, "attrib");
        assert_eq!(
            attribs,
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(2, 3, 12, 4),
                attrib_line(3, 3, 12, 5),
            ],
            "the plain mesh has no skin slot"
        );
        assert!(
            attribs.iter().all(
                |line| !line.starts_with(&format!("attrib {JOINTS_LOCATION} "))
                    && !line.starts_with(&format!("attrib {WEIGHTS_LOCATION} "))
            ),
            "the plain mesh binds neither skin slot: {attribs:?}"
        );
    }

    // One `vertexAttribPointer` per enabled slot, each with the size, stride
    // and offset that slot's data has: three f32 for position, normal and each
    // morph delta (12 bytes a vertex), four for the joint indices and weights
    // (16 bytes), and two for the UV pair (8 bytes), none normalised and none
    // offset into its buffer. A slot bound with another slot's stride reads
    // the next vertex's components into this one.
    //
    // MUT:position-attrib-stride — POSITION_ATTRIB stride 12 -> 16 reds slot 0.
    // MUT:normal-attrib-stride — NORMAL_ATTRIB stride 12 -> 16 reds slot 1.
    // MUT:morph-attrib-stride — morph_attrib's stride 12 -> 16 reds slots 2/3.
    // MUT:joint-attrib-stride — JOINTS_ATTRIB stride 16 -> 12 reds slot 6.
    // MUT:uv-attrib-size-stride — UV_ATTRIB (2, 8) -> (3, 12) reds slot 8.
    #[test]
    fn the_vao_binds_every_attribute_with_its_own_size_stride_and_offset() {
        let r = recorder::Recorder::default();
        let delta = |positions: Vec<[f32; 3]>| crate::gltf::MorphTarget {
            name: None,
            positions,
            normals: vec![],
        };
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            morph_targets: vec![
                delta(vec![[0.0, 1.0, 0.0]; 3]),
                delta(vec![[1.0, 0.0, 0.0]; 3]),
            ],
            joints: vec![[0, 1, 0, 0]; 3],
            weights: vec![[0.5, 0.5, 0.0, 0.0]; 3],
        };
        MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(2, 3, 12, 4),
                attrib_line(3, 3, 12, 5),
                attrib_line(6, 4, 16, 6),
                attrib_line(7, 4, 16, 7),
                attrib_line(8, 2, 8, 8),
            ],
            "position, normal, two morph deltas, joints, weights and uv, each with its own size/stride"
        );
    }

    // Every draw uploads the WHOLE u_joints array: the palette it has, and the
    // identity in the slots past it. The one program persists its uniforms from
    // draw to draw, so a skinned draw followed by a plain one would otherwise
    // read the skinned one's joints — and a mesh with no skin has a_joints0 and
    // a_weights0 disabled, which GL fills with `(0,0,0,1)` for both, i.e.
    // joint **1** at weight 1: only a padded tail makes that harmless.
    //
    // MUT:draw-skips-joint-identity — uploading only the palette's own length
    // reds the second block (a plain draw would upload nothing).
    // MUT:draw-palette-not-identity-padded — leaving the tail from the previous
    // draw reds the padded slots.
    #[test]
    fn every_draw_sets_the_whole_palette_and_the_identity_past_it() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let gpu = MeshOnGpu::upload(&r, &skinned_mesh(), &MeshMaterial::default());
        let mut frame = frame_of(&std::fs::read_to_string("../../scenes/anim/morph.toml").unwrap());
        assert_eq!(frame.draws.len(), 1);
        let first = crate::math::Mat4::trs([1.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]).0;
        let second = crate::math::Mat4::trs([0.0, 2.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]).0;
        frame.draws[0].joints = vec![first, second];
        // The same frame again with no palette at all.
        frame.draws.push(crate::scene::Draw {
            joints: vec![],
            ..frame.draws[0].clone()
        });
        draw_frame(&r, &program, &frame, &[("morph.glb", &gpu)]);
        assert_eq!(r.draws(), 2);
        let uploads = joint_uploads(&r, &program);
        assert_eq!(
            uploads.len(),
            2 * crate::gltf::MAX_JOINTS,
            "the whole array, on every draw"
        );
        let identity = crate::math::Mat4::IDENTITY.to_columns();
        let (one, two) = uploads.split_at(crate::gltf::MAX_JOINTS);
        assert_eq!(one[0], crate::math::Mat4(first).to_columns());
        assert_eq!(one[1], crate::math::Mat4(second).to_columns());
        assert!(
            one[2..].iter().all(|matrix| *matrix == identity),
            "the slots past the palette are the identity"
        );
        assert!(
            two.iter().all(|matrix| *matrix == identity),
            "a draw with no palette is the identity everywhere"
        );
    }

    // A textured mesh uploads a fourth vertex buffer for TEXCOORD_0 (bound at
    // slot 8), then the five textures in slot order: one createTexture,
    // activeTexture on TEXTURE0, bindTexture and a texImage2D each — the file's
    // decoded RGBA8 bytes at level 0 with an SRGB8_ALPHA8 internal format
    // (0x8c43 — the sampler decodes the sRGB texels to linear) for the base
    // colour, a 1×1 RGBA8 white fallback (0x8058) for the four slots the file
    // names none — then four texParameteri values a slot, and generateMipmap
    // because the file's min filter is LINEAR_MIPMAP_LINEAR.
    //
    // MUT:upload-skips-uv-buffer — passing None to vertex_array reds the attrib
    // line. MUT:active-texture-uses-unit-index — activeTexture with a unit index
    // (0, not 0x84c0) reds the unit assertion.
    // MUT:upload-rgba8-not-srgb — uploading the base-colour texture as RGBA8
    // (0x8058) reds the internal format in the texImage2D line below.
    #[test]
    fn a_textured_mesh_uploads_its_uvs_and_its_sampler() {
        let r = recorder::Recorder::default();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/texture.glb")).unwrap();
        let texture = model.texture.clone().unwrap();
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material_of(&model));
        assert!(!gpu.texture.fallback, "the file's own texture");
        assert_eq!((gpu.texture.width, gpu.texture.height), (8, 8));
        assert!(gpu.texture.mipmapped);
        // position, normal, indices, then the UV pair: four buffers.
        let buffers = lines_starting(&r, "buffer");
        assert_eq!(buffers.len(), 4, "{buffers:?}");
        let uv_q: f32 = model.mesh.uvs.iter().flatten().map(|v| v * v).sum();
        assert!(
            buffers[3].ends_with(&format!("q={uv_q:.3}")),
            "the fourth buffer is the UV pair ({uv_q}): {}",
            buffers[3]
        );
        assert_eq!(
            lines_starting(&r, "attrib"),
            vec![
                attrib_line(0, 3, 12, 1),
                attrib_line(1, 3, 12, 2),
                attrib_line(8, 2, 8, 4),
            ],
            "position and normal, then the UV attribute at slot 8 (two floats a vertex)"
        );
        // Five textures, created and bound in slot order: the file's base
        // colour, then the four slots this file names none of, each its 1×1
        // fallback. All five handles are distinct — one slot bound to another
        // slot's texture would sample the wrong image.
        assert_eq!(
            lines_starting(&r, "createTexture").len(),
            5,
            "{:?}",
            lines_starting(&r, "createTexture")
        );
        assert_eq!(
            lines_starting(&r, "activeTexture"),
            vec!["activeTexture 0x84c0".to_owned(); 5],
            "TEXTURE0 is the registry value, not a unit index"
        );
        let handles = [
            gpu.texture.handle,
            gpu.metallic_roughness_texture.handle,
            gpu.normal_texture.handle,
            gpu.occlusion_texture.handle,
            gpu.emissive_texture.handle,
        ];
        let binds = lines_starting(&r, "bindTexture");
        assert_eq!(binds.len(), 5, "{binds:?}");
        for (slot, handle) in handles.iter().enumerate() {
            assert_eq!(
                binds[slot],
                format!("bindTexture 0xde1 {handle:?}"),
                "slot {slot} binds its own texture"
            );
        }
        let mut distinct = handles.to_vec();
        distinct.sort_by_key(|handle| handle.0);
        distinct.dedup();
        assert_eq!(distinct.len(), 5, "five distinct textures");
        let uploads = lines_starting(&r, "texImage2D");
        assert_eq!(uploads.len(), 5, "{uploads:?}");
        let sum: u64 = texture.pixels.iter().map(|byte| u64::from(*byte)).sum();
        assert_eq!(
            uploads[0],
            format!(
                "texImage2D 0xde1 level=0 internal=0x8c43 8x8 border=0 format=0x1908 kind=0x1401 len=256 sum={sum}"
            ),
            "one SRGB8_ALPHA8 upload of the decoded bytes"
        );
        for (slot, upload) in uploads.iter().enumerate().skip(1) {
            let format = if slot == EMISSIVE_UNIT as usize {
                0x8c43
            } else {
                0x8058
            };
            assert_eq!(
                *upload,
                format!(
                    "texImage2D 0xde1 level=0 internal={format:#x} 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020"
                ),
                "slot {slot} is the white fallback in its slot's format"
            );
        }
        assert_eq!(
            lines_starting(&r, "texParameteri").len(),
            20,
            "four parameters a slot, five slots"
        );
        assert_eq!(
            slot_parameters(&r, 0),
            vec![
                "texParameteri 0xde1 0x2802 33071".to_owned(),
                "texParameteri 0xde1 0x2803 33071".to_owned(),
                "texParameteri 0xde1 0x2801 9987".to_owned(),
                "texParameteri 0xde1 0x2800 9729".to_owned(),
            ],
            "wrap S, wrap T, min filter, mag filter — each its own value"
        );
        for slot in 1..5 {
            assert_eq!(
                slot_parameters(&r, slot),
                vec![
                    "texParameteri 0xde1 0x2802 33071".to_owned(),
                    "texParameteri 0xde1 0x2803 33071".to_owned(),
                    "texParameteri 0xde1 0x2801 9729".to_owned(),
                    "texParameteri 0xde1 0x2800 9729".to_owned(),
                ],
                "slot {slot}'s fallback is clamp + linear, no mip chain"
            );
        }
        assert_eq!(
            lines_starting(&r, "generateMipmap"),
            vec!["generateMipmap 0xde1".to_owned()],
            "only the file's mipmapped min filter generates a chain (the fallbacks are Linear)"
        );
    }

    // The same upload with a plain min filter: no mip chain, and the sampler's
    // parameters carry REPEAT (0x2901) and NEAREST (0x2600) where the fixture
    // carries clamp and linear — every value reachable, not only the ones one
    // file happens to use.
    //
    // MUT:upload-always-generates-mipmaps — dropping the mipmapped() test reds
    // the empty generateMipmap assertion.
    #[test]
    fn a_texture_with_a_plain_min_filter_generates_no_mip_chain() {
        let r = recorder::Recorder::default();
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uvs: vec![[0.0, 0.0]; 3],
            indices: vec![0, 1, 2],
            morph_targets: vec![],
            joints: vec![],
            weights: vec![],
        };
        let texture = crate::gltf::Texture {
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255, 255],
            sampler: crate::gltf::Sampler {
                wrap_s: crate::gltf::Wrap::Repeat,
                wrap_t: crate::gltf::Wrap::Repeat,
                min_filter: crate::gltf::MinFilter::Linear,
                mag_filter: crate::gltf::Filter::Nearest,
            },
        };
        let gpu = MeshOnGpu::upload(
            &r,
            &mesh,
            &MeshMaterial {
                texture: Some(&texture),
                ..Default::default()
            },
        );
        assert!(!gpu.texture.mipmapped);
        assert!(
            lines_starting(&r, "generateMipmap").is_empty(),
            "{:?}",
            lines_starting(&r, "generateMipmap")
        );
        assert_eq!(
            slot_parameters(&r, 0),
            vec![
                "texParameteri 0xde1 0x2802 10497".to_owned(),
                "texParameteri 0xde1 0x2803 10497".to_owned(),
                "texParameteri 0xde1 0x2801 9729".to_owned(),
                "texParameteri 0xde1 0x2800 9728".to_owned(),
            ]
        );
    }

    // A mesh whose glb names no texture gets the 1×1 fallbacks of all five
    // slots: base colour and emissive are SRGB8_ALPHA8 255,255,255,255 (white is
    // 1.0 either way), the three linear data slots are plain RGBA8 255,255,255,255
    // (the neutral factor/occlusion/emissive texel), clamp + LINEAR both ways, no
    // mip chain (a min filter of LINEAR_MIPMAP_LINEAR with no chain is an
    // incomplete texture and samples black). The fallback flag is what boot
    // publishes as "none" for the base colour.
    //
    // MUT:fallback-not-white — uploading [0,0,0,255] reds the sum (1020)
    // assertions; MUT:linear-fallback-srgb — uploading the data slots' fallback
    // with the sRGB format reds their 0x8058 format; MUT:emissive-fallback-srgb
    // is the other direction on unit 4.
    #[test]
    fn a_mesh_with_no_texture_gets_the_white_fallback() {
        let r = recorder::Recorder::default();
        let mesh = skinned_mesh();
        let gpu = MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        for (slot, texture) in [
            ("base colour", &gpu.texture),
            ("metallic-roughness", &gpu.metallic_roughness_texture),
            ("normal", &gpu.normal_texture),
            ("occlusion", &gpu.occlusion_texture),
            ("emissive", &gpu.emissive_texture),
        ] {
            assert!(texture.fallback, "{slot} is the fallback");
            assert_eq!(
                (texture.width, texture.height),
                (1, 1),
                "{slot} is one texel"
            );
            assert!(!texture.mipmapped, "{slot} has no mip chain");
        }
        assert_eq!(gpu.normal_scale, 1.0, "glTF's default normal scale");
        assert_eq!(
            gpu.occlusion_strength, 1.0,
            "glTF's default occlusion strength"
        );
        assert_eq!(gpu.emissive_factor, [0.0, 0.0, 0.0], "no emission");
        assert_eq!(gpu.metallic_roughness, None, "no file factors");
        assert_eq!(
            lines_starting(&r, "texImage2D"),
            vec![
                "texImage2D 0xde1 level=0 internal=0x8c43 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned(),
                "texImage2D 0xde1 level=0 internal=0x8058 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned(),
                "texImage2D 0xde1 level=0 internal=0x8058 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned(),
                "texImage2D 0xde1 level=0 internal=0x8058 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned(),
                "texImage2D 0xde1 level=0 internal=0x8c43 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned(),
            ],
            "five opaque white texels: sRGB on the colour slots, RGBA8 on the data slots"
        );
        assert_eq!(lines_starting(&r, "texParameteri").len(), 20);
        for slot in 0..5 {
            assert_eq!(
                slot_parameters(&r, slot),
                vec![
                    "texParameteri 0xde1 0x2802 33071".to_owned(),
                    "texParameteri 0xde1 0x2803 33071".to_owned(),
                    "texParameteri 0xde1 0x2801 9729".to_owned(),
                    "texParameteri 0xde1 0x2800 9729".to_owned(),
                ],
                "slot {slot} is clamp + linear both ways"
            );
        }
    }

    // The two wrap axes are separate parameters: clamp on S (33071) and repeat
    // on T (10497) must reach TEXTURE_WRAP_S (0x2802) and TEXTURE_WRAP_T
    // (0x2803) respectively. The file fixtures have both axes equal, so only
    // an asymmetric sampler tells a swapped pair from a correct one.
    //
    // MUT:sampler-wrap-axes-swapped — uploading wrap_t to 0x2802 and wrap_s to
    // 0x2803 reds the first two texParameteri lines.
    #[test]
    fn the_two_wrap_axes_take_their_own_parameters() {
        let r = recorder::Recorder::default();
        let texture = crate::gltf::Texture {
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255, 255],
            sampler: crate::gltf::Sampler {
                wrap_s: crate::gltf::Wrap::ClampToEdge,
                wrap_t: crate::gltf::Wrap::Repeat,
                min_filter: crate::gltf::MinFilter::Linear,
                mag_filter: crate::gltf::Filter::Linear,
            },
        };
        TextureOnGpu::upload(&r, &texture);
        assert_eq!(
            lines_starting(&r, "texParameteri"),
            vec![
                "texParameteri 0xde1 0x2802 33071".to_owned(),
                "texParameteri 0xde1 0x2803 10497".to_owned(),
                "texParameteri 0xde1 0x2801 9729".to_owned(),
                "texParameteri 0xde1 0x2800 9729".to_owned(),
            ],
            "wrap S is clamp, wrap T is repeat, min and mag are linear"
        );
    }

    // All six glTF minification filters are six distinct GL constants, and
    // only the four mipmapped ones generate a mip chain. The reader tests pin
    // the enum; this pins what leaves for GL: TEXTURE_MIN_FILTER (0x2801) gets
    // each of 9728..=9987, and generateMipmap runs for the four mipmapped
    // values and for neither of the two plain ones.
    //
    // MUT:min-filter-constant — mapping one arm of min_filter_of to another
    // constant (e.g. LINEAR_MIPMAP_NEAREST -> LINEAR_MIPMAP_LINEAR) reds that
    // row's parameter line.
    // MUT:min-filter-mipmap-flag — answering `mipmapped()` true for Linear
    // reds that row's `gpu.mipmapped` flag, and the generateMipmap count with it.
    #[test]
    fn every_min_filter_reaches_its_own_constant_and_mip_decision() {
        let cases = [
            (crate::gltf::MinFilter::Nearest, 9728u32, false),
            (crate::gltf::MinFilter::Linear, 9729, false),
            (crate::gltf::MinFilter::NearestMipmapNearest, 9984, true),
            (crate::gltf::MinFilter::LinearMipmapNearest, 9985, true),
            (crate::gltf::MinFilter::NearestMipmapLinear, 9986, true),
            (crate::gltf::MinFilter::LinearMipmapLinear, 9987, true),
        ];
        for (min_filter, constant, mipmapped) in cases {
            let r = recorder::Recorder::default();
            let texture = crate::gltf::Texture {
                width: 1,
                height: 1,
                pixels: vec![255, 255, 255, 255],
                sampler: crate::gltf::Sampler {
                    wrap_s: crate::gltf::Wrap::Repeat,
                    wrap_t: crate::gltf::Wrap::Repeat,
                    min_filter,
                    mag_filter: crate::gltf::Filter::Linear,
                },
            };
            let gpu = TextureOnGpu::upload(&r, &texture);
            assert_eq!(gpu.mipmapped, mipmapped, "{min_filter:?}");
            let want = format!("texParameteri 0xde1 0x2801 {constant}");
            let parameters = lines_starting(&r, "texParameteri");
            assert!(
                parameters.contains(&want),
                "{min_filter:?}: {want:?} not in {parameters:?}"
            );
            assert_eq!(
                lines_starting(&r, "generateMipmap").len(),
                usize::from(mipmapped),
                "{min_filter:?}"
            );
        }
    }

    // Every draw binds all five slots to their own units (base colour 0, then
    // metallic-roughness 1, normal 2, occlusion 3, emissive 4) and uploads each
    // sampler's unit number: the program is shared, so a draw that skipped a
    // bind would sample whatever the previous one left bound (or the incomplete
    // texture before any draw, which reads opaque black). Five distinct units
    // are what make the five samplers independent; two draws on the same mesh
    // show the block runs every draw.
    //
    // MUT:draw-skips-texture-bind — removing the bind block reds both the bind
    // count and the sampler-uniform count. MUT:draw-binds-every-slot-to-zero —
    // hardcoding the unit to TEXTURE0 reds the activeTexture sequence and the
    // per-sampler unit uploads.
    #[test]
    fn every_draw_binds_every_slot_to_its_own_unit() {
        let uploads = recorder::Recorder::default();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/texture.glb")).unwrap();
        let gpu = MeshOnGpu::upload(&uploads, &model.mesh, &material_of(&model));
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let mut frame = frame_of(&std::fs::read_to_string("scenes/cube-texture.toml").unwrap());
        assert_eq!(frame.draws.len(), 1, "the fixture draws one model");
        assert_eq!(frame.draws[0].asset, "texture.glb");
        assert!(
            std::path::Path::new("scenes/texture.glb").is_file(),
            "the scene names a glb beside it, and the file is there"
        );
        frame.draws.push(frame.draws[0].clone());
        draw_frame(&r, &program, &frame, &[("texture.glb", &gpu)]);
        assert_eq!(r.draws(), 2);
        let slots = [
            (BASE_COLOR_UNIT, gpu.texture.handle, program.base_color),
            (
                METALLIC_ROUGHNESS_UNIT,
                gpu.metallic_roughness_texture.handle,
                program.metallic_roughness_texture,
            ),
            (
                NORMAL_UNIT,
                gpu.normal_texture.handle,
                program.normal_texture,
            ),
            (
                OCCLUSION_UNIT,
                gpu.occlusion_texture.handle,
                program.occlusion_texture,
            ),
            (
                EMISSIVE_UNIT,
                gpu.emissive_texture.handle,
                program.emissive_texture,
            ),
        ];
        // The registry values, spelled: `activeTexture` takes `TEXTURE0 + n`,
        // not the unit index. Literals, not `texture_unit` — an expectation
        // computed by the function under test moves with the mutation
        // (MUT:active-texture-uses-unit-index survived exactly that way once).
        let mut want_units = vec![
            "activeTexture 0x84c0".to_owned(),
            "activeTexture 0x84c1".to_owned(),
            "activeTexture 0x84c2".to_owned(),
            "activeTexture 0x84c3".to_owned(),
            "activeTexture 0x84c4".to_owned(),
        ];
        want_units.extend(want_units.clone());
        let mut want_binds = Vec::new();
        for _ in 0..2 {
            for (_, handle, _) in slots {
                want_binds.push(format!("bindTexture 0xde1 {handle:?}"));
            }
        }
        assert_eq!(lines_starting(&r, "activeTexture"), want_units);
        assert_eq!(lines_starting(&r, "bindTexture"), want_binds);
        for (unit, _, sampler) in slots {
            let uploads: Vec<String> = r
                .log()
                .into_iter()
                .filter(|line| line.starts_with(&format!("uniform1i {sampler:?} ")))
                .collect();
            assert_eq!(
                uploads.len(),
                2,
                "one upload a draw for unit {unit}: {uploads:?}"
            );
            assert!(
                uploads
                    .iter()
                    .all(|line| line.ends_with(&format!(" {unit}"))),
                "the slot's sampler reads unit {unit}: {uploads:?}"
            );
        }
        assert_eq!(
            r.log()
                .iter()
                .filter(
                    |line| line.starts_with(&format!("uniform4f {:?} ", program.base_color_factor))
                )
                .count(),
            2,
            "the draw's colour reaches the factor"
        );
        assert!(
            !r.log()
                .iter()
                .any(|line| line.starts_with(&format!("uniform4f {:?} ", program.base_color))),
            "and never the sampler's location"
        );
    }

    // The internal format follows the texture slot, not the renderer: the
    // colour slots (base colour, emissive) upload SRGB8_ALPHA8, and the same
    // upload path with `srgb = false` (`upload_linear`, which
    // `the_pbr_fixture_uploads_every_slot_with_its_own_format` pins for the data
    // slots) keeps RGBA8. Hardcoding SRGB8_ALPHA8 for every slot would decode
    // the metallic-roughness, normal and occlusion maps as sRGB and draw them
    // too dark; hardcoding RGBA8 for every slot is the other direction.
    //
    // MUT:linear-slot-uploaded-as-srgb — passing true in place of the `srgb`
    // argument reds the 0x8058 assertion.
    #[test]
    fn a_linear_texture_slot_keeps_the_plain_rgba8_format() {
        let r = recorder::Recorder::default();
        let gpu = TextureOnGpu::upload_rgba(
            &r,
            1,
            1,
            &[255, 255, 255, 255],
            crate::gltf::Sampler::default(),
            false,
        );
        assert!(!gpu.fallback);
        assert_eq!(
            lines_starting(&r, "texImage2D"),
            vec![
                "texImage2D 0xde1 level=0 internal=0x8058 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum=1020".to_owned()
            ],
            "a linear slot stays RGBA8"
        );
    }

    // A glb material's baseColorFactor reaches u_base_color_factor in place of
    // the document's colour: texture-factor.glb writes [0.5, 0.25, 0.75, 0.5]
    // and the scene names no colour, so the fallback grey [0.8, 0.8, 0.8, 1.0]
    // cannot be mistaken for the file's value.
    //
    // MUT:draw-ignores-file-factor — uploading `draw.base_color` unconditionally
    // reds this; MUT:factor-alpha-zeroed — dropping the fourth component (or
    // uploading a vec3) reds the exact vec4.
    #[test]
    fn a_gltf_material_factor_reaches_the_uniform() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/texture-factor.glb")).unwrap();
        assert_eq!(model.base_color_factor, Some([0.5, 0.25, 0.75, 0.5]));
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material_of(&model));
        let scene = concat!(
            "schema = 1\nid = \"factor\"\n\n",
            "[[nodes]]\nid = \"quad\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"texture-factor.glb\"\n",
        );
        let frame = frame_of(scene);
        assert_eq!(frame.draws.len(), 1);
        assert_eq!(
            frame.draws[0].base_color,
            [0.8, 0.8, 0.8, 1.0],
            "the document writes no colour, so its fallback is not the file's factor"
        );
        draw_frame(&r, &program, &frame, &[("texture-factor.glb", &gpu)]);
        assert_eq!(
            lines_starting(&r, &format!("uniform4f {:?} ", program.base_color_factor)),
            vec![format!(
                "uniform4f {:?} [0.5, 0.25, 0.75, 0.5]",
                program.base_color_factor
            )],
            "the file's factor is uploaded"
        );
    }

    // A glb with no material keeps the document's colour channel: the same
    // uniform receives the document's `color` after the CPU sRGB-to-linear
    // step (#ff0000 -> [1, 0, 0, 1]). With `None` factor on the mesh there is
    // no file value to replace it with.
    //
    // MUT:draw-drops-document-colour — uploading `mesh.base_color_factor`
    // without the `unwrap_or(draw.base_color)` never sets the uniform for this
    // mesh, and the assertion sees no line.
    #[test]
    fn a_file_without_a_material_keeps_the_document_colour() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let mesh = crate::Mesh {
            positions: vec![[0.0; 3]; 3],
            normals: vec![[0.0, 1.0, 0.0]; 3],
            uvs: vec![],
            indices: vec![0, 1, 2],
            morph_targets: vec![],
            joints: vec![],
            weights: vec![],
        };
        let gpu = MeshOnGpu::upload(&r, &mesh, &MeshMaterial::default());
        let scene = concat!(
            "schema = 1\nid = \"tinted\"\n\n",
            "[[nodes]]\nid = \"tri\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"plain.glb\"\ncolor = \"#ff0000\"\n",
        );
        let frame = frame_of(scene);
        assert_eq!(frame.draws.len(), 1);
        draw_frame(&r, &program, &frame, &[("plain.glb", &gpu)]);
        let factor = format!("uniform4f {:?} ", program.base_color_factor);
        let lines = lines_starting(&r, &factor);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(
            lines[0].ends_with(" [1.0, 0.0, 0.0, 1.0]"),
            "the document's #ff0000 reaches the uniform as linear red: {:?}",
            lines[0]
        );
    }

    /// Every value uploaded to one `uniform1f` location, in order.
    fn uniform_1f_uploads(r: &recorder::Recorder, location: Handle) -> Vec<f32> {
        r.log()
            .iter()
            .filter(|line| line.starts_with(&format!("uniform1f {location:?} ")))
            .map(|line| line.rsplit(' ').next().unwrap().parse::<f32>().unwrap())
            .collect()
    }

    // The five PBR slots upload in slot order with the formats glTF gives them:
    // base colour sRGB, metallic-roughness / normal / occlusion linear RGBA8,
    // emissive sRGB — and every slot its own image bytes, which the fixture
    // makes different per slot. A reader that dropped a slot, decoded
    // images[0] for all of them, or uploaded the data slots as sRGB draws the
    // wrong data.
    //
    // MUT:upload-drops-pbr-slots — answering the four new slots' fallbacks reds
    // the fallback assertions; MUT:pbr-linear-slots-srgb — uploading the data
    // slots with `srgb = true` reds their 0x8058 format lines;
    // MUT:pbr-emissive-linear — uploading the emissive map as RGBA8 reds its
    // 0x8c43 line.
    #[test]
    fn the_pbr_fixture_uploads_every_slot_with_its_own_format() {
        let r = recorder::Recorder::default();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/pbr.glb")).unwrap();
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material_of(&model));
        for (slot, texture) in [
            ("base colour", &gpu.texture),
            ("metallic-roughness", &gpu.metallic_roughness_texture),
            ("normal", &gpu.normal_texture),
            ("occlusion", &gpu.occlusion_texture),
            ("emissive", &gpu.emissive_texture),
        ] {
            assert!(!texture.fallback, "{slot} is the file's own texture");
        }
        assert_eq!(gpu.metallic_roughness, Some([0.5, 0.25]));
        assert_eq!(gpu.normal_scale, 0.5);
        assert_eq!(gpu.occlusion_strength, 0.75);
        assert_eq!(gpu.emissive_factor, [0.5, 0.25, 0.125]);
        let uploads = lines_starting(&r, "texImage2D");
        assert_eq!(uploads.len(), 5, "{uploads:?}");
        let base = model.texture.as_ref().unwrap();
        let base_sum: u64 = base.pixels.iter().map(|byte| u64::from(*byte)).sum();
        assert_eq!(
            uploads[0],
            format!(
                "texImage2D 0xde1 level=0 internal=0x8c43 {}x{} border=0 format=0x1908 kind=0x1401 len={} sum={base_sum}",
                base.width,
                base.height,
                base.pixels.len()
            ),
            "the base colour is the sRGB slot"
        );
        // One texel a data slot, with the internal format that slot needs: a
        // data map decoded as sRGB would arrive darker than the numbers it
        // stores; the colour slots keep SRGB8_ALPHA8.
        let slots = [
            (1, 0x8058u32, [0u8, 64, 128, 255]),
            (2, 0x8058, [128, 128, 255, 255]),
            (3, 0x8058, [64, 32, 64, 255]),
            (4, 0x8c43, [0, 255, 0, 255]),
        ];
        for (slot, format, texel) in slots {
            let sum: u64 = texel.iter().map(|byte| u64::from(*byte)).sum();
            assert_eq!(
                uploads[slot],
                format!(
                    "texImage2D 0xde1 level=0 internal={format:#x} 1x1 border=0 format=0x1908 kind=0x1401 len=4 sum={sum}"
                ),
                "slot {slot}"
            );
        }
        assert_eq!(
            lines_starting(&r, "generateMipmap").len(),
            5,
            "the fixture's sampler asks for mipmaps on every slot"
        );
        let mut handles = vec![
            gpu.texture.handle,
            gpu.metallic_roughness_texture.handle,
            gpu.normal_texture.handle,
            gpu.occlusion_texture.handle,
            gpu.emissive_texture.handle,
        ];
        handles.sort_by_key(|handle| handle.0);
        handles.dedup();
        assert_eq!(handles.len(), 5, "five distinct textures");
    }

    // The glTF material's metallic-roughness pair reaches the per-draw
    // uniforms, and the normal scale, occlusion strength, emissive factor and
    // has-normal flag with it. The document writes none of those, so the file's
    // numbers are what the shader reads — and they are not the document's
    // defaults (0.0 / 0.8 / 1.0 / 1.0 / [0,0,0]).
    //
    // MUT:draw-ignores-file-metallic-roughness — uploading the document's
    // channels unconditionally reds the pair; MUT:draw-normal-flag-always-zero
    // — uploading 0 for has_normal_texture reds the flag;
    // MUT:draw-normal-scale-defaulted / MUT:draw-occlusion-strength-defaulted
    // / MUT:draw-emissive-factor-defaulted — uploading the glTF default for
    // the scale / strength / emissive factor reds those assertions.

    // A material that writes the metallic/roughness FACTORS but no map is a
    // common glTF shape, and its pair must reach the uniforms whole. The one
    // fixture that writes factors without a map (`texture.glb`) writes the
    // document's own 0.0/0.8, so a gate that demanded a texture before using
    // the pair would stay green. This test hands the uploader a pair of
    // 1.0/0.2 with no texture and asserts the uniforms see it, not the
    // document's values.
    //
    // MUT:draw-factors-need-a-texture — gating the pair on `texture.is_some()`
    // reds the two assertions.
    #[test]
    fn a_gltf_material_that_writes_only_the_factors_reaches_the_uniforms() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/pbr.glb")).unwrap();
        let pair = crate::gltf::MetallicRoughness {
            texture: None,
            metallic_factor: 1.0,
            roughness_factor: 0.2,
        };
        let material = MeshMaterial {
            metallic_roughness: Some(&pair),
            ..material_of(&model)
        };
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material);
        let frame = frame_of(&std::fs::read_to_string("scenes/cube-pbr.toml").unwrap());
        assert_eq!(frame.draws[0].metallic, 0.0, "the document writes none");
        assert_eq!(frame.draws[0].roughness, 0.8, "the document's default");
        draw_frame(&r, &program, &frame, &[("pbr.glb", &gpu)]);
        assert_eq!(
            uniform_1f_uploads(&r, program.metallic),
            vec![1.0],
            "the file's factor wins over the document with no map in sight"
        );
        assert_eq!(uniform_1f_uploads(&r, program.roughness), vec![0.2]);
    }

    #[test]
    fn a_gltf_material_pbr_pair_reaches_the_uniforms() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/pbr.glb")).unwrap();
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material_of(&model));
        let frame = frame_of(&std::fs::read_to_string("scenes/cube-pbr.toml").unwrap());
        assert_eq!(frame.draws.len(), 1);
        assert_eq!(frame.draws[0].metallic, 0.0, "the document writes none");
        assert_eq!(frame.draws[0].roughness, 0.8, "the document's default");
        draw_frame(&r, &program, &frame, &[("pbr.glb", &gpu)]);
        assert_eq!(uniform_1f_uploads(&r, program.metallic), vec![0.5]);
        assert_eq!(uniform_1f_uploads(&r, program.roughness), vec![0.25]);
        assert_eq!(uniform_1f_uploads(&r, program.normal_scale), vec![0.5]);
        assert_eq!(
            uniform_1f_uploads(&r, program.occlusion_strength),
            vec![0.75]
        );
        assert_eq!(
            lines_starting(&r, &format!("uniform1i {:?} ", program.has_normal_texture)),
            vec![format!("uniform1i {:?} 1", program.has_normal_texture)],
            "the file's normal map is sampled"
        );
        assert_eq!(
            lines_starting(&r, &format!("uniform3f {:?} ", program.emissive_factor)),
            vec![format!(
                "uniform3f {:?} [0.5, 0.25, 0.125]",
                program.emissive_factor
            )]
        );
    }

    // The no-drift pin: a material-less file (the component's cube) draws with
    // the document's metallic/roughness channels exactly as before this slice,
    // and the document's default channels (0.0 / 0.8) are what the shipped
    // scenes write. The five fallbacks are white, the normal flag is 0, and the
    // scale/strength/emissive uniforms keep glTF's defaults — an untextured
    // surface samples nothing that tilts its normal or adds light. The texture
    // fixture, whose material writes 0.0 / 0.8, draws the same pair the
    // document defaults gave it before.
    //
    // MUT:draw-drops-document-metallic — uploading the document values only
    // when the file has none is the rule; answering glTF's 1.0 defaults for a
    // material-less file reds the document pair (the cube would turn metal).
    // MUT:draw-normal-flag-always-one — a material-less surface sampling the
    // white fallback as a normal reds the flag assertion.
    #[test]
    fn a_material_less_file_keeps_the_document_metallic_and_roughness() {
        let r = recorder::Recorder::default();
        let program = Program::link(&r).unwrap();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/cube.glb")).unwrap();
        assert_eq!(model.metallic_roughness, None, "the cube has no material");
        assert_eq!(model.normal_texture, None);
        assert_eq!(model.emissive_factor, [0.0, 0.0, 0.0]);
        let gpu = MeshOnGpu::upload(&r, &model.mesh, &material_of(&model));
        assert_eq!(gpu.metallic_roughness, None);
        let scene = concat!(
            "schema = 1\nid = \"plain\"\n\n",
            "[[nodes]]\nid = \"cube\"\nkind = \"model.gltf\"\n[nodes.config]\n",
            "asset = \"cube.glb\"\nmetallic = 0.9\nroughness = 0.2\n",
        );
        let frame = frame_of(scene);
        draw_frame(&r, &program, &frame, &[("cube.glb", &gpu)]);
        assert_eq!(
            uniform_1f_uploads(&r, program.metallic),
            vec![0.9],
            "the document's metallic reaches the uniform"
        );
        assert_eq!(
            uniform_1f_uploads(&r, program.roughness),
            vec![0.2],
            "the document's roughness reaches the uniform"
        );
        assert_eq!(uniform_1f_uploads(&r, program.normal_scale), vec![1.0]);
        assert_eq!(
            uniform_1f_uploads(&r, program.occlusion_strength),
            vec![1.0]
        );
        assert_eq!(
            lines_starting(&r, &format!("uniform1i {:?} ", program.has_normal_texture)),
            vec![format!("uniform1i {:?} 0", program.has_normal_texture)],
            "an untextured surface keeps its vertex normal"
        );
        assert_eq!(
            lines_starting(&r, &format!("uniform3f {:?} ", program.emissive_factor)),
            vec![format!(
                "uniform3f {:?} [0.0, 0.0, 0.0]",
                program.emissive_factor
            )],
            "no emission"
        );

        let texture_r = recorder::Recorder::default();
        let texture_program = Program::link(&texture_r).unwrap();
        let model = crate::gltf::read_glb(include_bytes!("../scenes/texture.glb")).unwrap();
        let gpu = MeshOnGpu::upload(&texture_r, &model.mesh, &material_of(&model));
        let frame = frame_of(&std::fs::read_to_string("scenes/cube-texture.toml").unwrap());
        assert_eq!(frame.draws.len(), 1);
        assert_eq!(
            (frame.draws[0].metallic, frame.draws[0].roughness),
            (0.0, 0.8),
            "the document's defaults are the fixture's own factors"
        );
        draw_frame(
            &texture_r,
            &texture_program,
            &frame,
            &[("texture.glb", &gpu)],
        );
        assert_eq!(
            uniform_1f_uploads(&texture_r, texture_program.metallic),
            vec![0.0]
        );
        assert_eq!(
            uniform_1f_uploads(&texture_r, texture_program.roughness),
            vec![0.8]
        );
    }
}
