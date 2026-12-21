//! The smallest glTF 2.0 binary reader that draws something: one mesh, one
//! primitive, `POSITION` / `NORMAL` / `TEXCOORD_0` / u16-or-u32 indices, up to
//! [`MAX_MORPH`] morph targets, one skin of at most [`MAX_JOINTS`] joints, and
//! a material's five texture slots (base colour, metallic-roughness, normal,
//! occlusion, emissive) as PNG, JPEG, WebP or AVIF embedded in the file.
//!
//! Why not a crate: `gltf` pulls `gltf-json` and a hundred types this never
//! names, and the whole point of this crate is a closure that compiles on
//! `wasm32-wasip2`. The format's binary layout is small enough to read by hand,
//! and every reader here says what it refused by name.
//!
//! What the morph half reads, and what it leaves on the table: each target's
//! `POSITION` delta, and the names from `mesh.extras.targetNames` (or the
//! primitive's `extras.targetNames`, which some exporters write instead). A
//! target's `NORMAL` delta is **read and not applied**: it sits in
//! [`MorphTarget::normals`] for the slice that lights a bent surface, while the
//! shader moves the vertex and keeps the base normal — so a morph that bends a
//! surface is lit as if it had not bent. The file's own `mesh.weights` (its
//! initial weights) are not read either: a target holds 0 until a document's
//! `anim.morph` drives it or the file's own clip does (`target.path =
//! "weights"`, [`ChannelPath::Weights`]).
//!
//! What the skin half reads, and what it leaves on the table: the file's
//! `nodes` (every node's `children` and its local `translation` / `rotation` /
//! `scale`, or a `matrix`), the `skins` entry the node drawing mesh 0 names
//! (its `joints` list and its `inverseBindMatrices`), and the primitive's
//! `JOINTS_0` / `WEIGHTS_0`. That is the whole of what a palette needs —
//! [`Skin`] carries the node tree so `skin` can compose each joint's global
//! transform — and no more: `skins[].skeleton` is not read (it names a root for
//! tools, not a transform), a second joint set (`JOINTS_1`) is refused by name,
//! a view whose `byteStride` interleaves more than one element is refused by
//! name, and the file's own `animations` read [`Clip`]s (`clip` samples them
//! and plays the one the document names) — a joint stays where the file's
//! node tree puts it until a pose or a clip moves it.
//!
//! What the animation half reads, and what it leaves on the table: every
//! `animations[]` entry's `name`, its `channels[]` (`target.node` resolved to
//! the node's name — or `#<index>` for an unnamed node — and `target.path` ∈
//! translation / rotation / scale / weights) and the sampler each channel names
//! (`input` = seconds, `output` = values, `interpolation` ∈ LINEAR (default),
//! STEP and CUBICSPLINE). What it refuses by name: any other path or
//! interpolation, a channel whose node or sampler does not exist, a sampler
//! whose input is not SCALAR f32, whose times are empty or not strictly
//! increasing, whose output width does not match its path (VEC3 f32 for
//! translation and scale, VEC4 f32 for rotation, SCALAR f32 for weights), whose
//! value count differs from what the interpolation and the key count call for,
//! a weights channel whose node draws no mesh 0 or whose mesh does not carry
//! the targets this reader weighs, two weights channels on one node, and two
//! clips with the same name.
//!
//! A channel's output is stored as [`Channel::values`]: one row a key — three
//! rows a key for CUBICSPLINE, the in-tangent, the value and the out-tangent
//! (glTF 2.0 Appendix C) — each row carrying [`Channel::width`] numbers in its
//! low slots. For `weights` the output accessor is one flat SCALAR f32 list
//! whose length is the mesh's morph-target count times the key count (three
//! times that for CUBICSPLINE): glTF 2.0's output table says "If the animated
//! property is `weights`, its array length is equal to the number of the mesh's
//! morph targets", and its cubic rule stores three output elements a key, an
//! output element being one block of those weights. A rotation's four numbers
//! are `(x, y, z, w)`, glTF's own order — the order [`Node`]'s `rotation`,
//! `tracks::Pose::orientation` and `math::Mat4::trs` all use, so nothing
//! reorders them; a VEC3 channel's stored row keeps a zero in its fourth slot,
//! and so does a weights row shorter than four.
//!
//! What the texture half reads, and what it leaves on the table: the
//! primitive's material, the `pbrMetallicRoughness.baseColorTexture` index on
//! it, the `textures[i]` image and `.sampler` that name a texture, the image
//! itself — a `bufferView` with `mimeType: "image/png"` (decoded by
//! [`minipng`]), `"image/jpeg"` (decoded by [`zune_jpeg`]), `"image/webp"`
//! (decoded by [`image_webp`]) or `"image/avif"` (decoded by [`avif_rust`]) —
//! or a `uri` naming a file beside the glb, and the material's
//! `baseColorFactor`, the linear RGBA multiplier glTF says a draw starts from.
//! minipng hands back RGBA8 directly; zune-jpeg hands RGB8, image-webp hands
//! RGB8 or RGBA8 depending on the file's alpha, and avif-rust hands RGBA8; the
//! two RGB8 cases are widened with an opaque alpha by `decode_jpeg_rgba8` and
//! `decode_webp_rgba8`, so all four arrive with the file's rows top-down, as
//! [`Texture`] says.
//!
//! `EXT_texture_webp` is read: when a texture carries the extension, the
//! extension's `source` is the image the texture draws, whether or not a base
//! `source` sits beside it ([`texture_image_index`] states the priority, and
//! that the extension is honoured even when `extensionsUsed` does not list
//! it). The extension only names the image; the image's own `mimeType` or
//! fetched bytes still decide the decoder.
//!
//! An image written as a `uri` is not fetched here: this reader reads bytes it
//! is handed, so it records the material slot and the relative path in
//! [`Model::external_images`] and leaves that slot empty until the caller
//! arrives with the file ([`install_external_images`]). The path is checked
//! before it is recorded, because the component reads files beside the glb and
//! nothing else: an absolute path ([`GlbError::ExternalUriAbsolute`] — a
//! leading slash, a Windows drive letter, a UNC path), a `..` segment
//! ([`GlbError::ExternalUriTraversal`], with `%2e` / `%2f` / `%5c` read as
//! the characters they encode so a server that decodes before resolving cannot
//! be walked out of) and every other scheme
//! ([`GlbError::ExternalUriScheme`] — an `http(s)` mirror is the page's
//! `resource-rewrite` hook, not a URL this reader resolves) are refused by
//! name. An image is embedded OR a uri (glTF's `oneOf`); a file that writes
//! both is read as the embedded image — the order three.js's loader checks — so
//! no request is made for a uri that sits beside a bufferView.
//!
//! A `uri` that is a `data:` URI is not fetched either, because its bytes are
//! already in the file: the reader parses RFC 2397
//! (`data:<mediatype>[;base64],<payload>`), decodes a base64 payload in place
//! and fills the material slot exactly as an embedded image does — no
//! [`ExternalImage`], no request, and none of the path rules above, because a
//! data URI is not a path (`..` or a leading slash in its text is payload,
//! not a way out of the directory). Only the `;base64` payload is read: a
//! URL-encoded payload is refused by name
//! ([`GlbError::ExternalUriDataEncoding`]) because its quoting and escaping
//! buy nothing over base64, which is what glTF exporters write. A URI with no
//! comma, a payload that is not valid base64, and a payload that is none of the
//! four formats when no type is declared are each refused by name
//! ([`GlbError::ExternalUriData`], [`GlbError::ExternalUriDataBase64`],
//! [`GlbError::ExternalUriDataFormat`]). The data URI's own media type decides
//! the decoder; when it writes none, the image's `mimeType` does; when neither
//! is written, the decoded bytes are sniffed. That is the same order a fetched
//! file follows — a declared type is honoured, and a file that lies about its
//! bytes fails in the named decoder rather than being sniffed into another one.
//!
//! What it does not read is refused by name: a `mimeType` that is neither PNG,
//! JPEG, WebP nor AVIF ([`GlbError::UnsupportedMime`]), an external image whose
//! fetched bytes are none of the four ([`GlbError::ExternalImageFormat`] — the
//! uri form usually carries no `mimeType` at all, so the bytes decide), an
//! animated WebP (a texture is one still image, not a frame of an animation),
//! an interlaced PNG (minipng decodes non-interlaced only; JPEG has no
//! interlace flag to refuse), a side past [`MAX_TEXTURE`], and a
//! `baseColorTexture.texCoord` other than 0 (this reader carries one UV set).
//! A KTX2 image — `mimeType: "image/ktx2"`, fetched bytes that start with the
//! KTX2 identifier, or a texture carrying `KHR_texture_basisu`
//! ([`GlbError::Ktx2NeedsTranscode`] / [`GlbError::BasisUniversalUnsupported`])
//! — is refused by name too, and the refusal says why: a `.ktx2` in glTF is
//! Basis Universal, whose ETC1S/UASTC data needs the transcoder this component
//! does not ship (its wasm size), so the file is asked to export PNG, JPEG,
//! WebP or AVIF.
//!
//! An AVIF image — `mimeType: "image/avif"`, a data URI whose media type is
//! `image/avif`, fetched bytes that start with an ISO-BMFF `ftyp` box whose
//! major brand is `avif` or `avis`, or a texture carrying `EXT_texture_avif`
//! that names such an image — is **decoded** by [`avif_rust`], a pure-Rust AVIF
//! (ISO-BMFF) container reader and AV1 still-image decoder (MIT). AVIF is AV1 in
//! an ISO-BMFF container, and this component carries its own decoder rather than
//! a C/C++ dav1d/libaom; the decoder is experimental and not bit-exact with
//! dav1d — its own suite checks the output against an FFmpeg oracle
//! (dav1d/libaom), and this reader pins the decoded texels of its fixture so a
//! regression is caught where there is no oracle. The extension is read to find
//! the image it names; a reader that ignored it would use the base `source`
//! fallback, which is a different picture.
//!
//! The same chain serves the material slots layered over the base colour:
//!
//! - `pbrMetallicRoughness.metallicRoughnessTexture` — linear data, not
//!   colour: the G channel is roughness and the B channel is metallic (glTF
//!   2.0's metallic-roughness section). `metallicFactor` (default 1.0) and
//!   `roughnessFactor` (default 1.0) multiply those two channels; with no
//!   texture they are the surface's metallic and roughness themselves. The
//!   pair takes glTF's 1.0/1.0 defaults for whichever factor the file leaves
//!   out, and is `Some` for EVERY material that exists — a material naming only
//!   a base colour gets 1.0/1.0, as glTF says. The pair is `None` only for a
//!   file with NO material at all, where the draw keeps the document's
//!   `metallic`/`roughness` (0.0/0.8): the component's own cube has no
//!   material, so every scene drawn before this slice draws the same picture,
//!   and the fixtures that predate it write 0.0/0.8 explicitly, so they do
//!   too.
//! - `normalTexture` — linear tangent-space normals, with `scale` (default
//!   1.0) multiplying the texel's x/y before the normal is renormalised.
//! - `occlusionTexture` — linear, the R channel is the occlusion, with
//!   `strength` (default 1.0): `1 + strength * (r - 1)`.
//! - `emissiveTexture` — **sRGB** (the specification says its RGB components
//!   are sRGB-encoded, unlike the three data textures above) — and
//!   `emissiveFactor` (default `[0,0,0]`), which multiplies it.
//!
//! Every slot needs `TEXCOORD_0` and refuses any other `texCoord` set, like
//! the base colour. An image that several slots share is decoded once per
//! slot; the samplers are independent (each `texture.sampler`).
//!
//! The base-colour factor is `Some` when the material names a
//! `baseColorTexture` or writes a `baseColorFactor` — glTF's default
//! `[1,1,1,1]` for a material that names only the texture — and `None` when it
//! names neither, where a draw keeps the document's `color` channel. The
//! document-native distinction between a file's materials and a flat colour
//! (native's `native = true`; see `gl` for the rule this component draws by)
//! is still not a switch here: the file's material wins whenever it names one
//! of these, and the document is the fallback.

#![forbid(unsafe_code)]

use crate::math::Mat4;
use base64::Engine as _;

/// How many morph targets one mesh may carry, which is also how many attribute
/// slots the shader gives them (`a_morph0..3` at locations 2..=5).
///
/// Four is a budget chosen here, not a limit of the API: a WebGL 2 context
/// guarantees sixteen vertex attribute slots (WebGL 1 guarantees eight, and
/// this program is `#version 300 es` on a `Webgl2` context). Position and
/// normal hold 0 and 1, these four hold 2..=5, one skin's `a_joints0` /
/// `a_weights0` hold 6 and 7 (`gl::JOINTS_LOCATION`, `gl::WEIGHTS_LOCATION`),
/// and `TEXCOORD_0` holds 8 (`gl::UV_LOCATION`): nine slots in use, leaving
/// 9..=15 (seven) for the tangents and colours a later slice will draw on.
/// Raising the budget means a fifth `a_morph` attribute, its uniform and a
/// fifth term in the vertex shader; no scene in this repository asks for one,
/// and a file with more than four is refused by name rather than drawn with
/// its last targets silently ignored.
pub const MAX_MORPH: usize = 4;

/// How many joints one skin may carry, which is also how long the vertex
/// stage's `u_joints` array is (four `vec4` of uniform space per joint).
///
/// Thirty-two is a budget chosen here, not a limit of glTF: a WebGL 2 context
/// guarantees **256 vertex uniform vectors**, this program's other vertex
/// uniforms spend twelve of them (`u_model` and `u_view_projection` are four
/// each, `u_morph[4]` is four), and one joint is four more — 12 + 32 × 4 = 140,
/// inside the guarantee with the matrix maths still to come. A file whose skin
/// is bigger is refused by name rather than drawn with its last joints stuck
/// at the bind pose: the corpus's own skinned model
/// (`scenes/probes/anim-clips/Soldier.glb`) has 49 joints and is refused
/// today, which is what the budget test pins. A uniform **buffer** is the
/// slice that lifts the ceiling; an array is what a `Gl` with one uniform call
/// per element can upload.
pub const MAX_JOINTS: usize = 32;

/// The largest side of a base-colour image this reader decodes: 1024 texels, so
/// one image is at most four megabytes of RGBA8.
///
/// A budget chosen here, not a limit of WebGL 2 (a context's `MAX_TEXTURE_SIZE`
/// is at least 2048). The image is decoded into the component's own linear
/// memory before the GPU sees it, and the glb arrives over the page's fetch, so
/// an image this reader cannot afford is refused by name
/// ([`GlbError::TooLargeImage`]) from the image's own header — before a byte of
/// pixel data is allocated.
pub const MAX_TEXTURE: u32 = 1024;

/// A PNG file's first eight bytes (its signature), used to tell a fetched
/// external image's format when the glb declares no `mimeType` and to read its
/// IHDR before the pixel buffer exists.
const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

/// A JPEG file's SOI marker, the two bytes that decide the format of a
/// fetched external image the glb declares no `mimeType` for.
const JPEG_SOI: [u8; 2] = [0xff, 0xd8];

/// A WebP file's RIFF wrapper: `RIFF` at byte 0 and the `WEBP` form type at
/// byte 8, with the file size between them. A fetched external image the glb
/// declares no `mimeType` for is sniffed by the pair: the lossless (VP8L) and
/// lossy (VP8) bitstreams and an extended (`VP8X`, alpha or animation) file all
/// sit behind the same wrapper.
const WEBP_RIFF: [u8; 4] = *b"RIFF";
const WEBP_FORM: [u8; 4] = *b"WEBP";

/// The KTX2 identifier, the twelve bytes a `.ktx2` file starts with
/// (`«KTX 20»\r\n\x1a\n`). A fetched image whose bytes start with this is
/// refused as KTX2 by name: a glTF texture is a `.ktx2` for exactly one reason,
/// `KHR_texture_basisu`, and Basis Universal needs a transcoder this component
/// does not ship. The KTX1 identifier (`«KTX 11»\xbb\r\n\x1a\n`) is not
/// matched — no glTF extension names it — so such a file is an unknown format
/// (`ExternalImageFormat`), not a named KTX2 refusal.
const KTX2_SIGNATURE: [u8; 12] = [
    0xab, 0x4b, 0x54, 0x58, 0x20, 0x32, 0x30, 0xbb, 0x0d, 0x0a, 0x1a, 0x0a,
];

/// An AVIF file's first box is an ISO-BMFF `ftyp` (file type): the box size at
/// bytes 0..4, the box type here, the major brand at bytes 8..12 and the
/// compatible brands after them. A glTF image with no declared `mimeType` is
/// sniffed by the type and the major brand, the two fields every AVIF writer
/// sets; the compatible-brand list is not searched, because a file whose major
/// brand is neither `avif` nor `avis` is not promising a still AVIF even when
/// `mif1` is one of its compatible brands.
const FTYP_BOX: [u8; 4] = *b"ftyp";

/// The major brands an AVIF image declares: `avif` for one still image,
/// `avis` for an AV1 image sequence (a sequence's primary item is still one
/// picture, which is what a glTF texture is).
const AVIF_BRANDS: [[u8; 4]; 2] = [*b"avif", *b"avis"];

/// A triangle mesh as the GPU takes it: positions and normals interleaved per
/// vertex, the index buffer, and the morph targets.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    /// `TEXCOORD_0` per vertex, the base-colour texture's coordinates. Empty
    /// when the primitive carries none — and a material that names a texture
    /// without them is refused ([`GlbError::TextureWithoutUv`]) rather than
    /// drawn sampling one texel forever.
    pub uvs: Vec<[f32; 2]>,
    pub indices: Vec<u32>,
    /// The morph targets in the file's order: slot `i` is `a_morph{i}`.
    /// Empty for a mesh with no `targets`.
    pub morph_targets: Vec<MorphTarget>,
    /// `JOINTS_0` per vertex: which skin slots weigh this vertex. Empty when
    /// the file carries no skin (every vertex then belongs to nothing).
    pub joints: Vec<[u16; 4]>,
    /// `WEIGHTS_0` per vertex, in the same slot order as `joints`. Empty when
    /// the file carries no skin.
    pub weights: Vec<[f32; 4]>,
}

/// One morph target: where each vertex moves, and the name a document drives
/// it by.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct MorphTarget {
    /// The slot's name from `extras.targetNames`; `None` for a file that
    /// names none, which a document then drives by `index`.
    pub name: Option<String>,
    /// The `POSITION` delta per vertex, in the base mesh's vertex order.
    pub positions: Vec<[f32; 3]>,
    /// The `NORMAL` delta per vertex; empty when the target has none. Read
    /// and **not applied**: the shader keeps the base normal (see the module
    /// docs), so this is here for the slice that lights a morph, not for this
    /// one.
    pub normals: Vec<[f32; 3]>,
}

/// How a texture's coordinates are wrapped when they leave `0..1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wrap {
    /// `CLAMP_TO_EDGE` — glTF's 33071.
    ClampToEdge,
    /// `REPEAT` — glTF's 10497, and the specification's default.
    Repeat,
}

/// A filter that names one texel or blends its neighbours: glTF's 9728
/// (`NEAREST`) and 9729 (`LINEAR`), which is also the whole domain of
/// `magFilter` — magnification never samples a mip level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    /// `NEAREST` (9728).
    Nearest,
    /// `LINEAR` (9729), the specification's default.
    Linear,
}

/// The minification filter: glTF's two plain values and its four mipmapped
/// ones.
///
/// The mipmapped four are kept apart rather than folded into [`Filter`]
/// because they ask for a mip chain: a texture whose min filter is one of them
/// and that has no mipmaps is *incomplete* in GL, and an incomplete texture
/// samples as black. `gl` therefore generates the chain when [`Self::mipmapped`]
/// answers true, and never otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MinFilter {
    /// `NEAREST` (9728).
    Nearest,
    /// `LINEAR` (9729).
    Linear,
    /// `NEAREST_MIPMAP_NEAREST` (9984).
    NearestMipmapNearest,
    /// `LINEAR_MIPMAP_NEAREST` (9985).
    LinearMipmapNearest,
    /// `NEAREST_MIPMAP_LINEAR` (9986).
    NearestMipmapLinear,
    /// `LINEAR_MIPMAP_LINEAR` (9987), and the default.
    LinearMipmapLinear,
}

impl MinFilter {
    /// Whether this filter samples a mip level, so the texture must carry one.
    pub fn mipmapped(self) -> bool {
        !matches!(self, MinFilter::Nearest | MinFilter::Linear)
    }
}

/// The sampler that reads a texture, with the specification's answer for every
/// field the file leaves out: repeat wrapping and auto filtering, i.e.
/// `REPEAT` + `LINEAR_MIPMAP_LINEAR` minification + `LINEAR` magnification
/// (glTF 2.0's sampler section says a missing sampler means "repeat wrapping and
/// auto filtering SHOULD be used").
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sampler {
    pub wrap_s: Wrap,
    pub wrap_t: Wrap,
    pub min_filter: MinFilter,
    pub mag_filter: Filter,
}

impl Default for Sampler {
    fn default() -> Sampler {
        Sampler {
            wrap_s: Wrap::Repeat,
            wrap_t: Wrap::Repeat,
            min_filter: MinFilter::LinearMipmapLinear,
            mag_filter: Filter::Linear,
        }
    }
}

/// One decoded base-colour image and the sampler that reads it: RGBA8, one byte
/// a channel, `width * height * 4` bytes in row-major order, the first row being
/// the one `texImage2D` stores at `v = 0`. A PNG, a JPEG and a WebP all write
/// their rows top-down, and glTF puts `v = 0` at the top of the image, so
/// `texImage2D`'s first-row-is-`v = 0` convention already matches every one of
/// them: this reader keeps the file's rows as written and does not flip them. (The
/// WIT upload has no `UNPACK_FLIP_Y_WEBGL` switch, and none is needed.)
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
    pub sampler: Sampler,
}

/// glTF's metallic-roughness pair: the linear texture whose G channel is
/// roughness and whose B channel is metallic, and the two factors that
/// multiply it. `Model::metallic_roughness` is `Some` for EVERY material that
/// exists — glTF's 1.0 default for whichever factor the file leaves out — and
/// `None` only for a file with no material at all, where a draw keeps the
/// document's `metallic`/`roughness` (the component's own cube).
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct MetallicRoughness {
    pub texture: Option<Texture>,
    pub metallic_factor: f32,
    pub roughness_factor: f32,
}

/// A material's `normalTexture`: the decoded linear tangent-space normal map
/// and its `scale` (glTF's default 1.0, multiplying the texel's x and y).
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct NormalTexture {
    pub texture: Texture,
    pub scale: f32,
}

/// A material's `occlusionTexture`: the decoded linear image whose R channel
/// is the occlusion, and its `strength` (glTF's default 1.0: the shader reads
/// `1 + strength * (r - 1)`).
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct OcclusionTexture {
    pub texture: Texture,
    pub strength: f32,
}

/// The material slot an external image fills — and, for the two slots whose
/// material entry carries a number beside the image, that number.
///
/// The slot's own fields are read from the glb's JSON when the file is parsed,
/// but the image is not: a file written as a `uri` arrives later, so the scale
/// (`normalTexture.scale`) and the strength (`occlusionTexture.strength`) ride
/// along here until [`install_external_images`] rebuilds the slot exactly as
/// the embedded path would have.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageSlot {
    /// `pbrMetallicRoughness.baseColorTexture` — sRGB colour.
    BaseColor,
    /// `pbrMetallicRoughness.metallicRoughnessTexture` — linear data.
    MetallicRoughness,
    /// `normalTexture` and its `scale` — linear data.
    Normal {
        /// `normalTexture.scale`, glTF's default 1.0.
        scale: f32,
    },
    /// `occlusionTexture` and its `strength` — linear data.
    Occlusion {
        /// `occlusionTexture.strength`, glTF's default 1.0.
        strength: f32,
    },
    /// `emissiveTexture` — sRGB colour.
    Emissive,
}

/// One material slot whose image is a FILE BESIDE THE GLB rather than bytes in
/// the glb's BIN chunk: what to fetch, where the decoded pixels go, and how to
/// read them.
///
/// The `uri` is the path the file wrote, already checked (`read_glb` refuses an
/// absolute path, a `..` segment and every other scheme by name). A `data:`
/// URI never becomes an `ExternalImage`: its bytes are already in the file, so
/// it is decoded at parse time and fills its slot before the fetch chain runs.
/// Resolving the `uri` against the glb's own directory is the caller's job,
/// because only the caller knows the URL the glb was fetched from
/// (`asset::external_url_of`).
#[allow(missing_docs)] // a field is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalImage {
    /// The `images[]` index this entry came from; every refusal names it.
    pub image: usize,
    /// The `uri` as the file wrote it: relative, and never outside the glb's
    /// directory.
    pub uri: String,
    /// The material slot the image fills once it arrives.
    pub slot: ImageSlot,
    /// The sampler `textures[i].sampler` names, read at parse time: it lives in
    /// the glb's JSON, so the decode after the fetch keeps it.
    pub sampler: Sampler,
    /// The `mimeType` the file declares, when it declares one this reader
    /// decodes: `image/png`, `image/jpeg` or `image/webp`. A declared
    /// `image/ktx2` is refused at parse time ([`GlbError::Ktx2NeedsTranscode`]),
    /// before any fetch. `None` — the usual case for a `uri` image — means the
    /// fetched bytes decide: the PNG signature, the JPEG `SOI` marker or the
    /// WebP RIFF wrapper, and the KTX2 identifier is refused by name, in
    /// [`install_external_images`]. A declared type is honoured, so a file that
    /// lies about its bytes fails in the named decoder instead of being sniffed
    /// into another one.
    pub mime: Option<&'static str>,
}

/// A glb as this renderer reads it: the one mesh the primitive draws, and the
/// skin that poses its vertices when the file carries one.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    pub mesh: Mesh,
    /// `Some` exactly when the node drawing mesh 0 names a `skin` **and** the
    /// primitive carries `JOINTS_0`/`WEIGHTS_0`; the two are refused apart
    /// otherwise (`WeightsWithoutSkin`, `SkinWithoutWeights`), because either
    /// half alone draws vertices weighted by a matrix nothing computed.
    pub skin: Option<Skin>,
    /// The base-colour texture the primitive's material names, decoded. `None`
    /// when the material (or the primitive) names none: a draw then binds a 1×1
    /// white texture, which is what makes the shader's one sampler complete
    /// whatever the file carries.
    pub texture: Option<Texture>,
    /// The `baseColorFactor` the primitive's material starts its base colour
    /// from, in glTF's **linear** RGBA (the factor multiplies the decoded
    /// texel; the texture's own transfer is undone by the GPU's sRGB internal
    /// format — see `gl::TextureOnGpu::upload`).
    ///
    /// `Some` when the material names a `baseColorTexture` or writes a
    /// `baseColorFactor`; a material naming only the texture gets glTF's
    /// default `[1,1,1,1]`. `None` when the primitive has no material, or
    /// the material names neither — a draw then keeps the document's `color`
    /// channel, which is the flat colour a material-less glb has always used.
    pub base_color_factor: Option<[f32; 4]>,
    /// The material's metallic-roughness texture and factors; `None` only for
    /// a file with no material at all, where a draw keeps the document's
    /// `metallic`/`roughness` channels.
    pub metallic_roughness: Option<MetallicRoughness>,
    /// The material's normal map and its scale; `None` when the material
    /// names no `normalTexture` (a draw then keeps the interpolated vertex
    /// normal).
    pub normal_texture: Option<NormalTexture>,
    /// The material's occlusion map and its strength; `None` when the
    /// material names no `occlusionTexture` (no occlusion).
    pub occlusion_texture: Option<OcclusionTexture>,
    /// The material's **sRGB** emissive texture; `None` when the material
    /// names no `emissiveTexture`.
    pub emissive_texture: Option<Texture>,
    /// The material's linear `emissiveFactor`, glTF's default `[0,0,0]` — no
    /// emission — when the file leaves it out or the primitive has no
    /// material.
    pub emissive_factor: [f32; 3],
    /// The material slots whose image the file names by `uri` — files beside
    /// the glb, not bytes in it, in the file's slot order. Empty for every file
    /// whose images are embedded, and for a `data:` URI (decoded at parse time
    /// instead). Each entry's slot stays `None` here until
    /// [`install_external_images`] decodes the fetched file into it; this list
    /// itself stays as provenance.
    pub external_images: Vec<ExternalImage>,
    /// Every `animations[]` entry the file carries, in the file's order. Empty
    /// for a file with none (or no `animations` key); `clip` chooses the one a
    /// document's `animation = "<clip>"` names and samples it.
    pub animations: Vec<Clip>,
    /// Every node of the file's scene graph, in the file's order — the tree a
    /// clip drives. The skin carries its own copy for the palette; this one is
    /// what places an UNSKINNED mesh (`clip::model_matrix`) and what a clip's
    /// non-joint targets are composed through.
    pub nodes: Vec<Node>,
    /// The index of the node that draws mesh 0 (the mesh this renderer draws),
    /// or `None` for a file whose nodes reference no mesh. Its world transform
    /// is the glb's own contribution to an unskinned draw's `u_model`.
    pub mesh_node: Option<usize>,
}

/// One file's skin: which scene nodes are its joints, and the inverse bind
/// matrix of each.
///
/// The joint list is the file's own order (`skin.joints`), so palette slot `k`
/// is `nodes[joints[k]]` and `inverse_bind_matrices[k]` — the slot index a
/// vertex's `JOINTS_0` component names.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Skin {
    pub joints: Vec<usize>,
    pub inverse_bind_matrices: Vec<Mat4>,
    /// Every node of the file, so a joint's global transform is composed down
    /// its parents: `nodes[i].children` is where the hierarchy is written.
    pub nodes: Vec<Node>,
}

/// One node of the file's scene graph: its name, its children and its local
/// transform.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub name: Option<String>,
    pub children: Vec<usize>,
    pub local: Local,
}

/// A node's local transform as the file writes it.
#[derive(Debug, Clone, PartialEq)]
pub enum Local {
    /// `translation` × `rotation` × `scale`, with the specification's defaults
    /// (the origin, the identity quaternion, unit scale) for a field the file
    /// leaves out. This is the shape a pose can move, part by part.
    Trs {
        /// The node's own position (`translation`), the origin when omitted.
        translation: [f32; 3],
        /// The quaternion in `x, y, z, w` order, as glTF stores it.
        rotation: [f32; 4],
        /// The node's own scale (`scale`), unit when omitted.
        scale: [f32; 3],
    },
    /// A node the file writes as its own 16-number `matrix`. There is no TRS
    /// to override, so a pose leaves it where the file put it (`posed` answers
    /// the matrix).
    Matrix(Mat4),
}

impl Local {
    /// The local matrix at a pose: a `Trs` node replaces the parts the pose
    /// speaks for (`posed_matrix`, the same per-part rule a document's
    /// `[nodes.transform]` follows), and a `Matrix` node ignores the pose.
    pub fn posed(&self, pose: &crate::tracks::Pose) -> Mat4 {
        match self {
            Local::Trs {
                translation,
                rotation,
                scale,
            } => crate::scene::posed_matrix(*translation, *rotation, *scale, pose),
            Local::Matrix(matrix) => *matrix,
        }
    }
}

/// One glTF animation clip: a name (when the file gives it one) and the
/// channels that drive nodes.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Clip {
    /// The clip's `name`. `None` for a clip the file leaves unnamed (or names
    /// with the empty string): a document's `animation = "<clip>"` can only
    /// choose a named one, which is what bevy_gltf's `named_animations` holds.
    pub name: Option<String>,
    /// The clip's channels in the file's order. Empty (or absent) means a clip
    /// that poses nothing — kept, chosen by name, and drawing the bind pose.
    pub channels: Vec<Channel>,
}

/// What a channel animates on its node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelPath {
    /// `translation`: the node's own position, three numbers.
    Translation,
    /// `rotation`: the node's orientation, a unit quaternion `(x, y, z, w)`.
    Rotation,
    /// `scale`: the node's scale, three numbers.
    Scale,
    /// `weights`: the morph-target weights of the mesh the node draws — one
    /// number a target, as one block a key (`width` = the mesh's target
    /// count). glTF 2.0's output table names the accessor type SCALAR for it;
    /// the block is what a key adds up to.
    Weights,
}

impl ChannelPath {
    /// The name glTF writes for it (`target.path`).
    pub fn name(self) -> &'static str {
        match self {
            ChannelPath::Translation => "translation",
            ChannelPath::Rotation => "rotation",
            ChannelPath::Scale => "scale",
            ChannelPath::Weights => "weights",
        }
    }
}

/// How a sampler reads between two keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Interpolation {
    /// A straight line between the keys; a rotation is slerped, not lerped
    /// (glTF 2.0: LINEAR on a rotation is spherical linear interpolation).
    Linear,
    /// The key's value held until the next one begins — glTF's STEP.
    Step,
    /// glTF's CUBICSPLINE: three numbers a key (in-tangent, value, out-tangent)
    /// read as a cubic Hermite polynomial between two keys. glTF 2.0 Appendix C
    /// interpolates each component and renormalizes a rotation; `clip` carries
    /// the formula and where it comes from.
    CubicSpline,
}

/// One channel of a clip: a node's property, its keys and how to read between
/// them.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Channel {
    /// The key the node answers to: its glTF node name, or `#<index>` for a
    /// node the file names with nothing (the spelling `skin` and `morph` use).
    pub target: String,
    pub path: ChannelPath,
    pub interpolation: Interpolation,
    /// The keys' times in seconds, validated non-empty and strictly
    /// increasing.
    pub times: Vec<f32>,
    /// The output rows: one a key for LINEAR and STEP, three a key for
    /// CUBICSPLINE (in-tangent, value, out-tangent). A row carries `width`
    /// numbers in its low slots; the slots past `width` stay zero.
    pub values: Vec<[f32; 4]>,
    /// How many numbers a row carries: three for translation and scale, four
    /// for rotation, and the mesh's morph-target count for weights. The
    /// sampler reads only these slots.
    pub width: usize,
}

/// What the reader refused.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum GlbError {
    #[error("not a glb: the magic is {0:?}")]
    Magic([u8; 4]),
    #[error("the JSON chunk is not first")]
    JsonNotFirst,
    #[error("no BIN chunk")]
    NoBin,
    #[error("the JSON chunk is not UTF-8")]
    JsonUtf8,
    #[error("the JSON does not parse: {0}")]
    Json(String),
    #[error("mesh {0} has {1} primitives; this reader draws one")]
    TooManyPrimitives(usize, usize),
    #[error("the primitive has no POSITION")]
    NoPosition,
    #[error(
        "accessor {0} is {1}, this reader reads VEC2 or VEC3 f32, VEC4 f32 or u8 or u16, MAT4 f32 and SCALAR u16 or u32"
    )]
    UnsupportedAccessor(usize, String),
    #[error("mesh {0} has {1} morph targets; this reader draws at most 4")]
    TooManyMorphTargets(usize, usize),
    #[error("morph target {0} of mesh 0 moves {1} vertices; the mesh has {2}")]
    MorphVertexCount(usize, usize, usize),
    #[error("accessor {0} is strided: {1} bytes a vertex for {2} bytes of data")]
    Strided(usize, usize, usize),
    #[error("the skin has {0} joints; this reader uploads at most 32")]
    TooManyJoints(usize),
    #[error("the skin's inverseBindMatrices has {0} matrices for {1} joints")]
    InverseBindCount(usize, usize),
    #[error("skin {0} names node {1} and the file has no such node")]
    SkinNode(usize, usize),
    #[error("node {0} is written as a matrix of {1} numbers, not sixteen")]
    NodeMatrix(usize, usize),
    #[error("{0} has {1} vertices; the mesh has {2}")]
    SkinVertexCount(&'static str, usize, usize),
    #[error("vertex {0} names joint {1}; the skin has {2} joints")]
    JointIndex(usize, u16, usize),
    #[error("the primitive carries JOINTS_0 and no WEIGHTS_0")]
    NoWeights,
    #[error("the primitive carries WEIGHTS_0 and no JOINTS_0")]
    NoJoints,
    #[error("the drawing node names skin {0} and the file has no such skin")]
    SkinMissing(usize),
    #[error("the skin's joints is not a list of node indices")]
    JointIndexList,
    #[error("the primitive carries JOINTS_0/WEIGHTS_0 and node {0} draws it with no skin")]
    WeightsWithoutSkin(usize),
    #[error("the node drawing the mesh names skin {0} and the primitive carries no JOINTS_0")]
    SkinWithoutWeights(usize),
    #[error("the primitive carries {0}; this reader reads one set of four")]
    ExtraJointSet(&'static str),
    #[error("vertex {0}'s skin weights sum to {1}; glTF's weights sum to 1")]
    WeightSum(usize, f32),
    #[error("vertex {0} has a skin weight that is not a finite number")]
    WeightNotFinite(usize),
    #[error("vertex {0} has a negative skin weight ({1}); glTF's weights are not negative")]
    WeightNegative(usize, f32),
    #[error("the material's {0} names a texture and the primitive carries no TEXCOORD_0")]
    TextureWithoutUv(&'static str),
    #[error("TEXCOORD_0 has {0} vertices; the mesh has {1}")]
    UvVertexCount(usize, usize),
    #[error("material {0} does not exist")]
    MaterialMissing(usize),
    #[error("material {0}'s {1} names no texture index")]
    TextureIndex(usize, &'static str),
    #[error("material {0} names texture {1} and the file has no such texture")]
    TextureMissing(usize, usize),
    #[error("material {0}'s {1} names TEXCOORD_{2}; this reader reads TEXCOORD_0")]
    TexCoordSet(usize, &'static str, usize),
    #[error("texture {0} names no image source")]
    ImageSource(usize),
    #[error("texture {0} names image {1} and the file has no such image")]
    ImageMissing(usize, usize),
    #[error("texture {0} names sampler {1} and the file has no such sampler")]
    SamplerMissing(usize, usize),
    #[error(
        "image {0}'s uri {1:?} is an absolute path; this reader reads a file beside the glb, never outside its directory"
    )]
    ExternalUriAbsolute(usize, String),
    #[error(
        "image {0}'s uri {1:?} has a `..` segment; this reader reads a file beside the glb, never outside its directory"
    )]
    ExternalUriTraversal(usize, String),
    #[error(
        "image {0}'s uri is a malformed data: URI; RFC 2397 is `data:<mediatype>[;base64],<payload>`"
    )]
    ExternalUriData(usize),
    #[error(
        "image {0}'s data: URI payload is not base64; this reader reads base64 payloads only (a URL-encoded payload's quoting and escaping are not worth their ambiguity, and base64 is what glTF exporters write)"
    )]
    ExternalUriDataEncoding(usize),
    #[error("image {0}'s data: URI payload does not decode as base64: {1}")]
    ExternalUriDataBase64(usize, String),
    #[error("image {0}'s data: URI payload is neither a PNG, a JPEG, a WebP nor an AVIF")]
    ExternalUriDataFormat(usize),
    #[error(
        "image {0}'s uri {1:?} names a scheme; this reader fetches a path relative to the glb's directory (a mirror is the page's resource-rewrite hook)"
    )]
    ExternalUriScheme(usize, String),
    #[error(
        "image {0} names {1:?}; the fetched bytes are neither a PNG, a JPEG, a WebP nor an AVIF"
    )]
    ExternalImageFormat(usize, String),
    #[error("the model names {0} external image(s); {1} were fetched")]
    ExternalImageCount(usize, usize),
    #[error(
        "image {0} is {1:?}; this reader decodes image/png, image/jpeg, image/webp and image/avif"
    )]
    UnsupportedMime(usize, String),
    #[error(
        "image {0} is KTX2; a glTF KTX2 texture is KHR_texture_basisu, and its Basis Universal data needs the ETC1S/UASTC transcoder this component does not ship (its wasm size), so export PNG, JPEG, WebP or AVIF instead"
    )]
    Ktx2NeedsTranscode(usize),
    #[error(
        "texture {0} carries KHR_texture_basisu (image {1}); Basis Universal data needs the ETC1S/UASTC transcoder this component does not ship (its wasm size), so export PNG, JPEG, WebP or AVIF instead"
    )]
    BasisUniversalUnsupported(usize, usize),
    #[error("image {0} has no bufferView")]
    ImageWithoutData(usize),
    #[error("image {0} is {1}x{2}; this reader decodes at most {3}x{3}")]
    TooLargeImage(usize, u32, u32, u32),
    #[error("image {0} is an interlaced PNG (Adam7); this reader decodes non-interlaced PNGs")]
    Interlaced(usize),
    #[error("image {0} is not a PNG: the signature starts {1:?}")]
    NotPng(usize, [u8; 4]),
    #[error("image {0}'s PNG does not decode: {1}")]
    Png(usize, String),
    #[error("image {0}'s JPEG does not decode: {1}")]
    Jpeg(usize, String),
    #[error("image {0}'s WebP does not decode: {1}")]
    Webp(usize, String),
    #[error("image {0}'s AVIF does not decode: {1}")]
    Avif(usize, String),
    #[error("image {0}'s JPEG decodes to {1} bytes; {2}x{3} RGB is {4}")]
    JpegLength(usize, usize, u32, u32, usize),
    #[error("image {0} decodes to {1} bytes; {2}x{3} RGBA8 is {4}")]
    ImageLength(usize, usize, u32, u32, usize),
    #[error("image {0} names bufferView {1} and the file has no such view")]
    ImageView(usize, usize),
    #[error("image {0}'s bufferView ends at byte {1} and the binary chunk is {2} bytes")]
    ImageBuffer(usize, usize, usize),
    #[error("{0} is present but malformed (the shape this field needs is not what the file wrote)")]
    Malformed(&'static str),
    #[error(
        "sampler {0} wraps with {1}; this reader reads REPEAT (10497) and CLAMP_TO_EDGE (33071)"
    )]
    UnsupportedWrap(usize, f64),
    #[error("sampler {0}'s {1} is {2}; this reader reads the glTF 2.0 filter values")]
    UnsupportedFilter(usize, &'static str, f64),
    #[error("two animations are named {0:?}; a clip name has to pick one")]
    DuplicateClip(String),
    #[error("animation {0} channel {1} names sampler {2} and the clip has no such sampler")]
    ClipSampler(usize, usize, usize),
    #[error("animation {0} channel {1} targets node {2}; the file has {3} node(s)")]
    ClipNode(usize, usize, usize, usize),
    #[error(
        "animation {0} channel {1} animates {2:?}; this reader animates translation, rotation, scale and weights"
    )]
    ClipPath(usize, usize, String),
    #[error(
        "animation {0} sampler {1} names interpolation {2:?}; this reader reads LINEAR, STEP and CUBICSPLINE"
    )]
    ClipInterpolation(usize, usize, String),
    #[error(
        "animation {0} channel {1} animates the `weights` of node {2}, which draws no mesh 0 this reader weighs"
    )]
    ClipWeightsNode(usize, usize, usize),
    #[error(
        "animation {0} channel {1} animates the weights of mesh 0, which carries {2} morph targets; this reader weighs one to four"
    )]
    ClipWeightsTargets(usize, usize, usize),
    #[error(
        "animation {0} channel {1}'s weights output is {2} numbers, not a whole number of {3}-weight blocks"
    )]
    ClipWeightsCount(usize, usize, usize, usize),
    #[error(
        "animation {0} animates the weights of node {1} twice; a mesh has one set of morph-target weights"
    )]
    DuplicateWeights(usize, usize),
    #[error("animation {0} channel {1}'s input accessor is {2}; times are SCALAR f32")]
    ClipInput(usize, usize, String),
    #[error(
        "animation {0} channel {1}'s times are not strictly increasing: key {2} is {3}, after {4}"
    )]
    ClipTimes(usize, usize, usize, f32, f32),
    #[error("animation {0} channel {1} has no keys; a sampler's input holds at least one")]
    ClipEmpty(usize, usize),
    #[error("animation {0} channel {1}'s input has {2} keys; the accessor declares {3}")]
    ClipKeyCount(usize, usize, usize, usize),
    #[error(
        "animation {0} channel {1} is {2} and its output accessor is {3}; this reader reads VEC3 f32 for translation and scale, VEC4 f32 for rotation and SCALAR f32 for weights"
    )]
    ClipOutput(usize, usize, &'static str, String),
    #[error(
        "animation {0} channel {1} has {2} output rows for {3} keys; LINEAR and STEP take one a key and CUBICSPLINE three"
    )]
    ClipValueCount(usize, usize, usize, usize),
}

/// A JSON value, read by hand: the glb's JSON is a few hundred bytes and one
/// nesting shape, and `serde_json` is a dependency this crate does not need
/// for that. Numbers are `f64`; integers are read through `as usize`.
#[allow(missing_docs)] // a variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    Null,
    Bool(bool),
    Number(f64),
    String(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

impl Json {
    /// A key of an object.
    pub fn get(&self, key: &str) -> Option<&Json> {
        match self {
            Json::Object(pairs) => pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    /// The element at `index`, when this is an array that has one there.
    /// The element at an index of an array.
    pub fn at(&self, index: usize) -> Option<&Json> {
        match self {
            Json::Array(items) => items.get(index),
            _ => None,
        }
    }

    /// The number as a `usize`, when it is a non-negative integer.
    pub fn as_usize(&self) -> Option<usize> {
        match self {
            Json::Number(n) if *n >= 0.0 && n.fract() == 0.0 => Some(*n as usize),
            _ => None,
        }
    }
}

/// A tiny recursive-descent JSON parser for the glb's chunk.
pub fn parse_json(text: &str) -> Result<Json, GlbError> {
    let bytes: Vec<char> = text.chars().collect();
    let mut at = 0usize;
    let value = parse_value(&bytes, &mut at)?;
    Ok(value)
}

fn skip_ws(b: &[char], at: &mut usize) {
    while *at < b.len() && b[*at].is_whitespace() {
        *at += 1;
    }
}

fn parse_value(b: &[char], at: &mut usize) -> Result<Json, GlbError> {
    skip_ws(b, at);
    match b.get(*at) {
        Some('{') => {
            *at += 1;
            let mut pairs = Vec::new();
            skip_ws(b, at);
            if b.get(*at) == Some(&'}') {
                *at += 1;
                return Ok(Json::Object(pairs));
            }
            loop {
                skip_ws(b, at);
                let key = match parse_value(b, at)? {
                    Json::String(s) => s,
                    _ => return Err(GlbError::Json("object key is not a string".into())),
                };
                skip_ws(b, at);
                if b.get(*at) != Some(&':') {
                    return Err(GlbError::Json("expected ':'".into()));
                }
                *at += 1;
                let value = parse_value(b, at)?;
                pairs.push((key, value));
                skip_ws(b, at);
                match b.get(*at) {
                    Some(',') => *at += 1,
                    Some('}') => {
                        *at += 1;
                        return Ok(Json::Object(pairs));
                    }
                    _ => return Err(GlbError::Json("expected ',' or '}'".into())),
                }
            }
        }
        Some('[') => {
            *at += 1;
            let mut items = Vec::new();
            skip_ws(b, at);
            if b.get(*at) == Some(&']') {
                *at += 1;
                return Ok(Json::Array(items));
            }
            loop {
                items.push(parse_value(b, at)?);
                skip_ws(b, at);
                match b.get(*at) {
                    Some(',') => *at += 1,
                    Some(']') => {
                        *at += 1;
                        return Ok(Json::Array(items));
                    }
                    _ => return Err(GlbError::Json("expected ',' or ']'".into())),
                }
            }
        }
        Some('"') => {
            *at += 1;
            let mut s = String::new();
            while let Some(&c) = b.get(*at) {
                *at += 1;
                match c {
                    '"' => return Ok(Json::String(s)),
                    '\\' => {
                        let escaped = b.get(*at).copied().unwrap_or('"');
                        *at += 1;
                        s.push(match escaped {
                            'n' => '\n',
                            't' => '\t',
                            'r' => '\r',
                            other => other,
                        });
                    }
                    other => s.push(other),
                }
            }
            Err(GlbError::Json("unterminated string".into()))
        }
        Some('t') => {
            expect_word(b, at, "true")?;
            Ok(Json::Bool(true))
        }
        Some('f') => {
            expect_word(b, at, "false")?;
            Ok(Json::Bool(false))
        }
        Some('n') => {
            expect_word(b, at, "null")?;
            Ok(Json::Null)
        }
        Some(_) => {
            let start = *at;
            while *at < b.len() && matches!(b[*at], '0'..='9' | '-' | '+' | '.' | 'e' | 'E') {
                *at += 1;
            }
            text_of(b, start, *at)
                .parse::<f64>()
                .map(Json::Number)
                .map_err(|e| GlbError::Json(format!("bad number: {e}")))
        }
        None => Err(GlbError::Json("unexpected end".into())),
    }
}

fn expect_word(b: &[char], at: &mut usize, word: &str) -> Result<(), GlbError> {
    for c in word.chars() {
        if b.get(*at) != Some(&c) {
            return Err(GlbError::Json(format!("expected {word}")));
        }
        *at += 1;
    }
    Ok(())
}

fn text_of(b: &[char], start: usize, end: usize) -> String {
    b[start..end].iter().collect()
}

/// Read the glb's two chunks: the JSON and the BIN.
fn chunks(bytes: &[u8]) -> Result<(Json, &[u8]), GlbError> {
    if bytes.len() < 12 || &bytes[0..4] != b"glTF" {
        let mut magic = [0u8; 4];
        magic.copy_from_slice(&bytes[0..4.min(bytes.len())]);
        return Err(GlbError::Magic(magic));
    }
    let mut at = 12usize;
    let mut json = None;
    let mut bin = None;
    while at + 8 <= bytes.len() {
        let length =
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize;
        let kind = &bytes[at + 4..at + 8];
        let body = &bytes[(at + 8).min(bytes.len())..(at + 8 + length).min(bytes.len())];
        match kind {
            b"JSON" => {
                if json.is_some() {
                    return Err(GlbError::JsonNotFirst);
                }
                let text = std::str::from_utf8(body).map_err(|_| GlbError::JsonUtf8)?;
                json = Some(parse_json(text)?);
            }
            b"BIN\0" => bin = Some(body),
            _ => {}
        }
        at += 8 + length;
    }
    let json = json.ok_or(GlbError::JsonNotFirst)?;
    let bin = bin.ok_or(GlbError::NoBin)?;
    Ok((json, bin))
}

/// The accessor's declared `(componentType, type)` pair — what its bytes are,
/// as opposed to how wide one element of them is. The width table in [`view`]
/// leaves pairs that share a width indistinguishable (a `VEC4` of four u8 and a
/// `VEC4` of four u16 both say "four things"), so a reader that must read one
/// specific pair asks for it here.
fn declared(json: &Json, accessor_index: usize) -> Result<(usize, String), GlbError> {
    let accessor = json
        .get("accessors")
        .and_then(|a| match a {
            Json::Array(items) => Some(items),
            _ => None,
        })
        .and_then(|a| a.get(accessor_index))
        .ok_or_else(|| GlbError::UnsupportedAccessor(accessor_index, "no such accessor".into()))?;
    let component = accessor
        .get("componentType")
        .and_then(Json::as_usize)
        .unwrap_or(0);
    let kind = accessor
        .get("type")
        .and_then(|t| match t {
            Json::String(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("")
        .to_owned();
    Ok((component, kind))
}

/// The accessor's bytes, with the width of one element (so the caller can
/// tell a u16 index list from a u32 one).
fn view<'a>(
    bin: &'a [u8],
    json: &Json,
    accessor_index: usize,
) -> Result<(&'a [u8], usize), GlbError> {
    let accessors = json.get("accessors").and_then(|a| match a {
        Json::Array(items) => Some(items),
        _ => None,
    });
    let accessor = accessors
        .and_then(|a| a.get(accessor_index))
        .ok_or_else(|| GlbError::UnsupportedAccessor(accessor_index, "no such accessor".into()))?;
    let view_index = accessor
        .get("bufferView")
        .and_then(Json::as_usize)
        .ok_or_else(|| GlbError::UnsupportedAccessor(accessor_index, "no bufferView".into()))?;
    let views = json.get("bufferViews").and_then(|v| match v {
        Json::Array(items) => Some(items),
        _ => None,
    });
    let view = views.and_then(|v| v.get(view_index)).ok_or_else(|| {
        GlbError::UnsupportedAccessor(accessor_index, "no such bufferView".into())
    })?;
    let offset = view.get("byteOffset").and_then(Json::as_usize).unwrap_or(0)
        + accessor
            .get("byteOffset")
            .and_then(Json::as_usize)
            .unwrap_or(0);
    let length = accessor.get("count").and_then(Json::as_usize).unwrap_or(0);
    let component = accessor
        .get("componentType")
        .and_then(Json::as_usize)
        .unwrap_or(0);
    let kind = accessor
        .get("type")
        .and_then(|t| match t {
            Json::String(s) => Some(s.as_str()),
            _ => None,
        })
        .unwrap_or("");
    let width = match (component, kind) {
        // TEXCOORD_0: two f32.
        (5126, "VEC2") => 8,
        (5126, "VEC3") => 12,
        // WEIGHTS_0: four f32.
        (5126, "VEC4") => 16,
        // inverseBindMatrices: sixteen f32.
        (5126, "MAT4") => 64,
        // JOINTS_0: four u8 or four u16, the file's own joint order.
        (5121, "VEC4") => 4,
        (5123, "VEC4") => 8,
        (5123, "SCALAR") => 2,
        // UNSIGNED_INT indices: what `tools/make_glb.py` writes for its
        // fixtures, and what the GPU side already draws.
        (5125, "SCALAR") => 4,
        // A sampler's input: the key times, in seconds.
        (5126, "SCALAR") => 4,
        _ => {
            return Err(GlbError::UnsupportedAccessor(
                accessor_index,
                format!("{kind} {component}"),
            ));
        }
    };
    // A view that steps over more bytes per element than the element itself
    // interleaves several attributes; reading it packed would put the next
    // vertex's bytes where this vertex's fourth component belongs. Refused by
    // name rather than misread (the corpus's Soldier writes JOINTS_0 and
    // WEIGHTS_0 into one view of stride 32).
    let stride = view
        .get("byteStride")
        .and_then(Json::as_usize)
        .unwrap_or(width);
    if stride != width {
        return Err(GlbError::Strided(accessor_index, stride, width));
    }
    let end = (offset + length * width).min(bin.len());
    Ok((&bin[offset.min(bin.len())..end], width))
}

/// Read mesh 0, primitive 0, as a `Mesh`: its vertices, its indices, its morph
/// targets (at most `MAX_MORPH`, refused by name beyond) and its per-vertex
/// joint indices and weights (`JOINTS_0` / `WEIGHTS_0`, empty when the mesh has
/// neither).
///
/// The mesh alone. A file that carries a skin is read by [`read_glb`], which
/// also checks the skin against the mesh's `JOINTS_0` / `WEIGHTS_0`; a caller
/// that only wants the geometry cannot tell whether the vertices move.
pub fn read_mesh(bytes: &[u8]) -> Result<Mesh, GlbError> {
    let (json, bin) = chunks(bytes)?;
    read_primitive(&json, bin)
}

/// Read a glb as this renderer draws it: mesh 0's single primitive, and the
/// skin that poses its vertices when the file carries one.
///
/// Everything the two halves say about skinning has to agree, and each
/// disagreement is a file this renderer cannot draw honestly: a skin whose
/// primitive carries no joint attributes poses nothing, joint attributes whose
/// node names no skin are weights for a matrix nothing computed, more than
/// [`MAX_JOINTS`] joints is more palette than the shader has, and a joint index
/// at or past the palette is undefined behaviour in GLSL (not a clamp).
pub fn read_glb(bytes: &[u8]) -> Result<Model, GlbError> {
    let (json, bin) = chunks(bytes)?;
    let mesh = read_primitive(&json, bin)?;
    let skin = read_skin(&json, bin)?;
    let material = read_material(&json, bin, !mesh.uvs.is_empty())?;
    let animations = read_animations(&json, bin)?;
    let drawn = mesh_node(&json, 0);
    match (&skin, mesh.joints.is_empty()) {
        (Some(_), true) => {
            let index = drawn
                .and_then(|(_, node)| node.get("skin").and_then(Json::as_usize))
                .unwrap_or(0);
            return Err(GlbError::SkinWithoutWeights(index));
        }
        (None, false) => {
            let node = drawn.map(|(index, _)| index).unwrap_or(0);
            return Err(GlbError::WeightsWithoutSkin(node));
        }
        _ => {}
    }
    if let Some(skin) = &skin {
        if skin.joints.len() > MAX_JOINTS {
            return Err(GlbError::TooManyJoints(skin.joints.len()));
        }
        // The shader indexes `u_joints` with these numbers: an index past the
        // palette is undefined in GLSL, not a clamp, so it is refused here.
        for (vertex, joints) in mesh.joints.iter().enumerate() {
            for &joint in joints {
                if usize::from(joint) >= skin.joints.len() {
                    return Err(GlbError::JointIndex(vertex, joint, skin.joints.len()));
                }
            }
        }
    }
    let nodes = read_nodes(&json)?;
    let mesh_node = mesh_node(&json, 0).map(|(index, _)| index);
    Ok(Model {
        mesh,
        skin,
        texture: material.texture,
        base_color_factor: material.base_color_factor,
        metallic_roughness: material.metallic_roughness,
        normal_texture: material.normal_texture,
        occlusion_texture: material.occlusion_texture,
        emissive_texture: material.emissive_texture,
        emissive_factor: material.emissive_factor,
        external_images: material.external_images,
        animations,
        nodes,
        mesh_node,
    })
}

/// Install the files this model's `images[]` named by `uri`: `fetched[i]` is
/// the bytes beside the glb for `model.external_images[i]`, in that list's
/// order (the file's slot order).
///
/// Each file is decoded to RGBA8 with the sampler read from the glb's own
/// `textures[i].sampler` and put into its material slot, rebuilding the slot
/// exactly as the embedded path did. Nothing is installed unless every entry
/// has a fetched file: a short or long list is refused by name
/// ([`GlbError::ExternalImageCount`]), because a slot would otherwise draw
/// its 1×1 fallback and nothing would say the image never arrived.
///
/// A declared `mimeType` decides the decoder (`ExternalImage::mime`); a file
/// that declares none — the usual shape for a `uri` image — is decided by its
/// bytes: the PNG signature, the JPEG SOI marker, the WebP RIFF wrapper or an
/// ISO-BMFF `ftyp` box with an `avif`/`avis` major brand. Bytes that are none
/// of the four are refused by name
/// ([`GlbError::ExternalImageFormat`]), and bytes that start with the KTX2
/// identifier are refused as KTX2 ([`GlbError::Ktx2NeedsTranscode`]) rather
/// than as an unknown format: the file is a Basis Universal texture and the
/// reason it cannot be drawn is the missing transcoder. A declared type that
/// does not match its bytes fails in that type's decoder instead of being
/// sniffed into another one.
/// (A `data:` URI image never appears in the list: the reader decoded it while
/// it parsed the glb, so there is nothing to fetch and nothing to install.)
pub fn install_external_images(model: &mut Model, fetched: &[Vec<u8>]) -> Result<(), GlbError> {
    if fetched.len() != model.external_images.len() {
        return Err(GlbError::ExternalImageCount(
            model.external_images.len(),
            fetched.len(),
        ));
    }
    // Cloned out so the model can be written slot by slot while each entry is
    // still read; the list itself stays as provenance.
    let entries = model.external_images.clone();
    for (entry, bytes) in entries.iter().zip(fetched.iter()) {
        let texture = decode_external(entry, bytes)?;
        match entry.slot {
            ImageSlot::BaseColor => model.texture = Some(texture),
            ImageSlot::MetallicRoughness => {
                // An external metallic-roughness image can only exist on a
                // material, so the pair is already `Some`; glTF's 1.0/1.0
                // defaults keep the shape honest if that ever changed.
                let pair = model.metallic_roughness.get_or_insert(MetallicRoughness {
                    texture: None,
                    metallic_factor: 1.0,
                    roughness_factor: 1.0,
                });
                pair.texture = Some(texture);
            }
            ImageSlot::Normal { scale } => {
                model.normal_texture = Some(NormalTexture { texture, scale });
            }
            ImageSlot::Occlusion { strength } => {
                model.occlusion_texture = Some(OcclusionTexture { texture, strength });
            }
            ImageSlot::Emissive => model.emissive_texture = Some(texture),
        }
    }
    Ok(())
}

/// One fetched external image, decoded: the `mimeType` the file declared, or
/// the bytes' own signature when it declared none.
fn decode_external(entry: &ExternalImage, bytes: &[u8]) -> Result<Texture, GlbError> {
    let mime = match entry.mime {
        Some(mime) => mime,
        None => match sniff_image(bytes) {
            Some(mime) => mime,
            // Before the unknown-format refusal: the bytes say what the file
            // is, and what it is needs a transcoder, not a different decoder.
            None if bytes.starts_with(&KTX2_SIGNATURE) => {
                return Err(GlbError::Ktx2NeedsTranscode(entry.image));
            }
            None => {
                return Err(GlbError::ExternalImageFormat(
                    entry.image,
                    entry.uri.clone(),
                ));
            }
        },
    };
    let (width, height, pixels) = decode_image_bytes(entry.image, mime, bytes)?;
    Ok(Texture {
        width,
        height,
        pixels,
        sampler: entry.sampler,
    })
}

/// Decode an image whose type is already decided, by one of the four decoders
/// this component carries. One function so an embedded image, a fetched file
/// and a `data:` URI payload cannot drift apart; a type outside the four is
/// refused here, before any decoder sees the bytes.
fn decode_image_bytes(
    image: usize,
    mime: &str,
    bytes: &[u8],
) -> Result<(u32, u32, Vec<u8>), GlbError> {
    match mime {
        "image/png" => decode_png_rgba8(image, bytes),
        "image/jpeg" => decode_jpeg_rgba8(image, bytes),
        "image/webp" => decode_webp_rgba8(image, bytes),
        "image/avif" => decode_avif_rgba8(image, bytes),
        _ => Err(GlbError::UnsupportedMime(image, mime.to_owned())),
    }
}

/// The format `bytes` start with, by the four signatures a file this reader
/// decodes can carry: the PNG signature, the JPEG `SOI` marker, the WebP RIFF
/// wrapper or an ISO-BMFF `ftyp` box whose major brand is `avif` or `avis`.
/// `None` for anything else — the caller names it (a fetched file by its path,
/// a data URI by its image index) — and a KTX2 identifier is caught before
/// this, because its refusal says what is missing rather than that the format
/// is unknown.
fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&PNG_SIGNATURE) {
        Some("image/png")
    } else if bytes.starts_with(&JPEG_SOI) {
        Some("image/jpeg")
    } else if is_webp(bytes) {
        Some("image/webp")
    } else if is_avif(bytes) {
        Some("image/avif")
    } else {
        None
    }
}

/// Whether `bytes` start with the WebP RIFF wrapper — `RIFF` at byte 0 and the
/// `WEBP` form type at byte 8: what a fetched external image the glb declares
/// no `mimeType` for is sniffed by.
fn is_webp(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes[..4] == WEBP_RIFF && bytes[8..12] == WEBP_FORM
}

/// Whether `bytes` start with an ISO-BMFF `ftyp` box whose major brand names an
/// AVIF image — what a fetched external image the glb declares no `mimeType`
/// for (or a data URI with no media type) is sniffed by. [`FTYP_BOX`] at bytes
/// 4..8 and [`AVIF_BRANDS`] at bytes 8..12 are the two fields a real file always
/// writes; a `ftyp` with a different major brand is some other ISO-BMFF format
/// and stays unknown to this reader.
fn is_avif(bytes: &[u8]) -> bool {
    bytes.len() >= 12
        && bytes[4..8] == FTYP_BOX
        && AVIF_BRANDS.iter().any(|brand| bytes[8..12] == *brand)
}

/// Mesh 0, primitive 0: positions, normals, indices, morph targets and the
/// skin's per-vertex joint indices and weights.
fn read_primitive(json: &Json, bin: &[u8]) -> Result<Mesh, GlbError> {
    let primitives = json
        .get("meshes")
        .and_then(|m| m.at(0))
        .and_then(|m| m.get("primitives"))
        .and_then(|p| match p {
            Json::Array(items) => Some(items),
            _ => None,
        })
        .ok_or(GlbError::TooManyPrimitives(0, 0))?;
    if primitives.len() != 1 {
        return Err(GlbError::TooManyPrimitives(0, primitives.len()));
    }
    let prim = &primitives[0];
    let attributes = prim.get("attributes").ok_or(GlbError::NoPosition)?;
    let position_index = attributes
        .get("POSITION")
        .and_then(Json::as_usize)
        .ok_or(GlbError::NoPosition)?;
    let normal_index = attributes.get("NORMAL").and_then(Json::as_usize);
    let index_index = prim.get("indices").and_then(Json::as_usize);
    let uv_index = attributes.get("TEXCOORD_0").and_then(Json::as_usize);

    let positions = read_vec3(view(bin, json, position_index)?.0);
    let normals = match normal_index {
        Some(i) => read_vec3(view(bin, json, i)?.0),
        None => positions.iter().map(|_| [0.0, 1.0, 0.0]).collect(),
    };
    let indices = match index_index {
        Some(i) => {
            let (bytes, width) = view(bin, json, i)?;
            // A u16 or a u32 index list, by the accessor's own component type.
            if width == 4 {
                read_u32(bytes)
            } else {
                read_u16(bytes)
            }
        }
        None => (0..positions.len() as u32).collect(),
    };
    // TEXCOORD_0 is VEC2 FLOAT. The declared pair is checked before the bytes
    // are read for the same reason WEIGHTS_0's is: the width table would take
    // four bytes of a normalised u8 pair as one f32 pair (half the vertices),
    // and would take a VEC3's first eight bytes as a VEC2.
    let uvs = match uv_index {
        Some(index) => {
            let (component, kind) = declared(json, index)?;
            if (component, kind.as_str()) != (5126, "VEC2") {
                return Err(GlbError::UnsupportedAccessor(
                    index,
                    format!("TEXCOORD_0 {kind} {component}"),
                ));
            }
            read_vec2(view(bin, json, index)?.0)
        }
        None => Vec::new(),
    };
    if !uvs.is_empty() && uvs.len() != positions.len() {
        // One coordinate pair a vertex: a shorter array is a WebGL
        // INVALID_OPERATION at draw time, and a longer one means the two
        // attributes are not the same vertex stream.
        return Err(GlbError::UvVertexCount(uvs.len(), positions.len()));
    }
    let morph_targets = read_targets(json, bin, prim, positions.len())?;
    // One joint set of four influences. glTF allows a second (`JOINTS_1` /
    // `WEIGHTS_1`) for eight; this shader has one `a_joints0` / `a_weights0`,
    // so a file with more is refused by name rather than drawn with half its
    // weights silently dropped.
    for extra in ["JOINTS_1", "WEIGHTS_1"] {
        if attributes.get(extra).is_some() {
            return Err(GlbError::ExtraJointSet(extra));
        }
    }
    let joints = match attributes.get("JOINTS_0").and_then(Json::as_usize) {
        Some(index) => {
            let (bytes, width) = view(bin, json, index)?;
            // Four u8 or four u16, by the accessor's own component type.
            if width == 4 {
                read_u8x4(bytes)
            } else {
                read_u16x4(bytes)
            }
        }
        None => Vec::new(),
    };
    let weights = match attributes.get("WEIGHTS_0").and_then(Json::as_usize) {
        Some(index) => {
            // WEIGHTS_0 is `VEC4` `FLOAT`. Checking only the width would take
            // four bytes to a row of a legal normalised u8/u16 weights array —
            // which the vertex-count check further down would report as a
            // mismatch, naming the wrong problem — and would accept a `MAT4`
            // of sixteen floats as four vertices' weights. The declared pair
            // is refused by name instead: normalised integer weights are not
            // read here yet.
            //
            // MUT:weight-type-unchecked — dropping this check reds
            // `an_integer_or_matrix_weight_array_is_refused_by_name`.
            let (component, kind) = declared(json, index)?;
            if (component, kind.as_str()) != (5126, "VEC4") {
                return Err(GlbError::UnsupportedAccessor(
                    index,
                    format!("WEIGHTS_0 {kind} {component}"),
                ));
            }
            read_f32x4(view(bin, json, index)?.0)
        }
        None => Vec::new(),
    };
    // glTF requires the pair: weights without indices weigh nothing, and
    // indices without weights would be read through an attribute the shader
    // leaves disabled. GL's default for a disabled attribute is `(0,0,0,1)`
    // for EVERY slot, so the joint slot reads joint **1** at weight 1 — not
    // joint 0 (`gl` says the same next to the identity fill).
    match (joints.is_empty(), weights.is_empty()) {
        (true, false) => return Err(GlbError::NoJoints),
        (false, true) => return Err(GlbError::NoWeights),
        // No skin attributes at all: a static mesh, and the two lists stay
        // empty rather than being padded to the vertex count.
        (true, true) => {}
        (false, false) => {
            // One entry per vertex, both sides: a short attribute array is a
            // WebGL INVALID_OPERATION at draw time and nothing here would know.
            if joints.len() != positions.len() {
                return Err(GlbError::SkinVertexCount(
                    "JOINTS_0",
                    joints.len(),
                    positions.len(),
                ));
            }
            if weights.len() != positions.len() {
                return Err(GlbError::SkinVertexCount(
                    "WEIGHTS_0",
                    weights.len(),
                    positions.len(),
                ));
            }
            // glTF's rule for WEIGHTS_0 is a MUST on the sign (no negative
            // weight) and a SHOULD on the sum (close to 1, within 2e-7 times
            // the number of non-zero weights). This reader enforces the sign,
            // refuses a non-finite weight, and takes the sum as a hard rule
            // with a wider tolerance — an exporter's f32 rounding, not a
            // licence: a quarter off is not a rounding. The shader takes the
            // numbers as written, so a negative weight extrapolates the vertex
            // away from its joint and a NaN turns it into nothing.
            //
            // MUT:weight-nan-unchecked — dropping the finite test reds
            // `a_negative_or_non_finite_weight_is_refused`;
            // MUT:weight-negative-unchecked — dropping the sign test reds the
            // same test; MUT:weight-sum-unchecked — dropping the sum test reds
            // `a_vertex_whose_weights_do_not_sum_to_one_is_refused`.
            for (vertex, row) in weights.iter().enumerate() {
                if !row.iter().all(|weight| weight.is_finite()) {
                    return Err(GlbError::WeightNotFinite(vertex));
                }
                if let Some(weight) = row.iter().find(|weight| **weight < 0.0) {
                    return Err(GlbError::WeightNegative(vertex, *weight));
                }
                let sum: f32 = row.iter().sum();
                if (sum - 1.0).abs() > 1e-3 {
                    return Err(GlbError::WeightSum(vertex, sum));
                }
            }
        }
    }
    Ok(Mesh {
        positions,
        normals,
        uvs,
        indices,
        morph_targets,
        joints,
        weights,
    })
}

/// What the primitive's material says, as this reader reads it — every slot
/// is `None`/`0`/`1` as glTF's own defaults leave it when the primitive
/// has no material.
#[derive(Default)]
struct MaterialRead {
    texture: Option<Texture>,
    base_color_factor: Option<[f32; 4]>,
    metallic_roughness: Option<MetallicRoughness>,
    normal_texture: Option<NormalTexture>,
    occlusion_texture: Option<OcclusionTexture>,
    emissive_texture: Option<Texture>,
    emissive_factor: [f32; 3],
    /// The slots whose image is a `uri` beside the glb, in the order the
    /// material names them; see [`MaterialRead::slot`].
    external_images: Vec<ExternalImage>,
}

impl MaterialRead {
    /// Record what one slot's texture read answered. An embedded image lands
    /// in its slot now; an external one is queued for
    /// [`install_external_images`] and the slot stays empty — the metallic
    /// pair, the normal scale and the occlusion strength were already read, and
    /// an external entry carries the two slot-specific numbers back to the
    /// install.
    fn slot(&mut self, read: SlotTexture, slot: ImageSlot) {
        match read {
            SlotTexture::Embedded(texture) => match slot {
                ImageSlot::BaseColor => self.texture = Some(texture),
                ImageSlot::MetallicRoughness => {
                    // The pair exists for every material (the caller sets it
                    // before reading the slot), so this fallback is the
                    // material-less shape that cannot reach it; glTF's 1.0/1.0
                    // defaults keep the struct honest if it ever does.
                    let pair = self.metallic_roughness.get_or_insert(MetallicRoughness {
                        texture: None,
                        metallic_factor: 1.0,
                        roughness_factor: 1.0,
                    });
                    pair.texture = Some(texture);
                }
                ImageSlot::Normal { scale } => {
                    self.normal_texture = Some(NormalTexture { texture, scale });
                }
                ImageSlot::Occlusion { strength } => {
                    self.occlusion_texture = Some(OcclusionTexture { texture, strength });
                }
                ImageSlot::Emissive => self.emissive_texture = Some(texture),
            },
            SlotTexture::External {
                image,
                uri,
                mime,
                sampler,
            } => self.external_images.push(ExternalImage {
                image,
                uri,
                slot,
                sampler,
                mime,
            }),
        }
    }
}

/// The primitive's material: the base-colour image and factor, the
/// metallic-roughness texture and factors, the normal map and its scale, the
/// occlusion map and its strength, and the emissive texture and factor.
///
/// Nothing is read when the primitive has no material, and every slot is
/// `None` when the material does not name it. The base-colour factor is
/// `Some` when the material names a `baseColorTexture` or writes a
/// `baseColorFactor` — glTF's default `[1,1,1,1]` for a material that
/// names only the texture — and `None` when it names neither, where a draw
/// keeps the document's `color` channel (`gl::draw_frame` chooses). The
/// metallic-roughness pair is `Some` for every material with glTF's 1.0
/// defaults and `None` only when the file has no material at all — a
/// deliberate difference from the base colour, whose factor stays `None`
/// when the material names neither a texture nor a factor.
///
/// Everything else the chain could get wrong is refused by name before a
/// pixel is decoded: a field that is present but not the shape it needs
/// (`Malformed`), a material or texture or image index that names nothing, a
/// texture with no `source`, a `uri` image whose path leaves the glb's
/// directory or names a non-data scheme (`ExternalUri*`), a `mimeType` that is
/// neither PNG, JPEG, WebP nor AVIF (an `image/ktx2` is
/// [`GlbError::Ktx2NeedsTranscode`]; a `KHR_texture_basisu` texture is
/// [`GlbError::BasisUniversalUnsupported`]; an `EXT_texture_avif` texture is
/// followed to the image it names, and that image's own type decides the
/// decoder), a `data:`
/// URI that is not the base64 form or whose payload does not decode
/// (`ExternalUriData*`), a missing `bufferView` on an image that names no
/// `uri`, a factor that is not the numbers glTF's schema calls for
/// (`Malformed`), and (in the decoders) an interlaced PNG or a side past
/// [`MAX_TEXTURE`]. An image written as a relative `uri` is not refused: it is
/// recorded in `external_images` for the caller to fetch and install, and a
/// `data:` URI is decoded in place instead.
///
/// `has_uv` is whether the primitive carries `TEXCOORD_0`: a texture with no
/// coordinates samples one texel at every vertex, so the pair is refused
/// together rather than drawn as a flat colour.
fn read_material(json: &Json, bin: &[u8], has_uv: bool) -> Result<MaterialRead, GlbError> {
    let mut material_read = MaterialRead::default();
    let Some(primitive) = json
        .get("meshes")
        .and_then(|meshes| meshes.at(0))
        .and_then(|mesh| mesh.get("primitives"))
        .and_then(|primitives| primitives.at(0))
    else {
        return Ok(material_read);
    };
    let Some(material_index) = index_of(primitive, "material", "material")? else {
        return Ok(material_read);
    };
    let material = json
        .get("materials")
        .and_then(|materials| materials.at(material_index))
        .ok_or(GlbError::MaterialMissing(material_index))?;
    let pbr = material.get("pbrMetallicRoughness");
    let base_color = pbr.and_then(|pbr| pbr.get("baseColorTexture"));
    // glTF's default factor is white, and a material that names only the
    // texture still starts from it. A material that names neither a texture nor
    // a factor leaves the base colour to the document, which is the flat colour
    // a material-less glb has always used (see the module docs).
    material_read.base_color_factor = match pbr.and_then(|pbr| pbr.get("baseColorFactor")) {
        Some(value) => Some(read_factor_array::<4>(value, "baseColorFactor")?),
        None if base_color.is_some() => Some([1.0, 1.0, 1.0, 1.0]),
        None => None,
    };
    if let Some(base_color) = base_color {
        let read = read_texture_slot(
            json,
            bin,
            base_color,
            material_index,
            "baseColorTexture",
            "baseColorTexture.texCoord",
            has_uv,
        )?;
        material_read.slot(read, ImageSlot::BaseColor);
    }
    // The metallic-roughness pair: glTF's 1.0 defaults for whichever factor the
    // file leaves out. A material that exists ALWAYS answers a pair (glTF's
    // defaults when it writes none); the pair stays `None` only for a file
    // with no material at all, where the document's `metallic`/`roughness`
    // remain the draw's (the cube). Here `material_read` exists, so the pair
    // is always Some.
    let metallic = number_of(pbr, "metallicFactor", "metallicFactor")?;
    let roughness = number_of(pbr, "roughnessFactor", "roughnessFactor")?;
    material_read.metallic_roughness = Some(MetallicRoughness {
        texture: None,
        metallic_factor: metallic.unwrap_or(1.0),
        roughness_factor: roughness.unwrap_or(1.0),
    });
    if let Some(reference) = pbr.and_then(|pbr| pbr.get("metallicRoughnessTexture")) {
        let read = read_texture_slot(
            json,
            bin,
            reference,
            material_index,
            "metallicRoughnessTexture",
            "metallicRoughnessTexture.texCoord",
            has_uv,
        )?;
        material_read.slot(read, ImageSlot::MetallicRoughness);
    }
    if let Some(reference) = material.get("normalTexture") {
        let scale = number_of(Some(reference), "scale", "normalTexture.scale")?.unwrap_or(1.0);
        let read = read_texture_slot(
            json,
            bin,
            reference,
            material_index,
            "normalTexture",
            "normalTexture.texCoord",
            has_uv,
        )?;
        material_read.slot(read, ImageSlot::Normal { scale });
    }
    if let Some(reference) = material.get("occlusionTexture") {
        let strength =
            number_of(Some(reference), "strength", "occlusionTexture.strength")?.unwrap_or(1.0);
        let read = read_texture_slot(
            json,
            bin,
            reference,
            material_index,
            "occlusionTexture",
            "occlusionTexture.texCoord",
            has_uv,
        )?;
        material_read.slot(read, ImageSlot::Occlusion { strength });
    }
    material_read.emissive_factor = match material.get("emissiveFactor") {
        Some(value) => read_factor_array::<3>(value, "emissiveFactor")?,
        None => [0.0, 0.0, 0.0],
    };
    if let Some(reference) = material.get("emissiveTexture") {
        let read = read_texture_slot(
            json,
            bin,
            reference,
            material_index,
            "emissiveTexture",
            "emissiveTexture.texCoord",
            has_uv,
        )?;
        material_read.slot(read, ImageSlot::Emissive);
    }
    Ok(material_read)
}

/// What one texture slot's read answered: the decoded image (bytes embedded in
/// the glb or carried by a `data:` URI's payload), or the relative `uri` of a
/// file beside the glb that the caller must fetch and install.
enum SlotTexture {
    Embedded(Texture),
    External {
        image: usize,
        uri: String,
        mime: Option<&'static str>,
        sampler: Sampler,
    },
}

/// The text a fetch would actually request: WHATWG URL parsing removes
/// leading/trailing C0 controls and spaces, and strips every TAB/LF/CR
/// ANYWHERE in the string, before the scheme or path is looked at. Validating
/// the raw text let `"/etc/passwd"`, `"\\t//host/x"` and
/// `"glb/.\\t./secret.png"` through: each looks relative to this reader and
/// absolute (or a traversal) to the browser that fetches it. So the
/// normalisation the fetch will do is done here first, and the normalised
/// string is what gets checked, parsed and recorded.
fn normalise_external_uri(uri: &str) -> Result<String, GlbError> {
    let trimmed = uri.trim_matches(|c: char| c <= ' ');
    let normalised: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if normalised.is_empty() {
        return Err(GlbError::Malformed("image.uri"));
    }
    Ok(normalised)
}

/// Refuse an image `uri` that names anything but a relative file inside the
/// glb's own directory. The rules, and why:
///
/// - an absolute path — a leading `/` (`/etc/passwd`, `//host/x`), a leading
///   backslash (`\\host\x`) or a Windows drive (`C:/x`) — names a file
///   outside the page's directory tree, so it is refused by name;
/// - a scheme — a `:` before the first separator. A `data:` URI never reaches
///   this check: it is decoded as a data URI before the path rules run, because
///   a data URI is not a path. Every other scheme (an absolute `http(s)` URL)
///   is refused as a scheme, because this reader resolves a relative path only
///   — a mirror is the page's `resource-rewrite` hook;
/// - a `..` segment, after reading `%2e`, `%2f` and `%5c` as `.`, `/` and
///   backslash so a server that percent-decodes before resolving cannot be
///   walked out of. The percent-decoded form is used ONLY for this test; the
///   recorded `uri` is the file's own text;
/// - an empty uri: nothing to fetch, and a request for `""` would mean the
///   page itself.
fn check_external_uri(image: usize, uri: &str) -> Result<String, GlbError> {
    let normalised = normalise_external_uri(uri)?;
    let absolute = normalised.starts_with('/')
        || normalised.starts_with('\\')
        || matches!(normalised.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic());
    if absolute {
        return Err(GlbError::ExternalUriAbsolute(image, normalised));
    }
    let head = normalised.split(['/', '\\']).next().unwrap_or("");
    if head.contains(':') {
        return Err(GlbError::ExternalUriScheme(image, normalised));
    }
    let decoded = normalised
        .to_ascii_lowercase()
        .replace("%2e", ".")
        .replace("%2f", "/")
        .replace("%5c", "\\");
    if decoded.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(GlbError::ExternalUriTraversal(image, normalised));
    }
    Ok(normalised)
}

/// The body of a `data:` URI — everything after `data:` — or `None` for a
/// relative path or another scheme. The scheme is read the way the path check
/// reads one (a `:` before the first separator) and compared ASCII
/// case-insensitively: URL schemes are case-insensitive, and a browser resolves
/// `DATA:` exactly like `data:`.
fn data_uri_body(uri: &str) -> Option<&str> {
    let head = uri.split(['/', '\\']).next().unwrap_or("");
    let (scheme, _) = head.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("data") {
        return None;
    }
    Some(&uri[scheme.len() + 1..])
}

/// The media type and payload of a `data:` URI body
/// (`<mediatype>[;base64],<payload>`), or the refusal.
///
/// The media type may be empty (RFC 2397's shorthand): this reader then takes
/// the `images[i].mimeType`, and with none there either, sniffs the decoded
/// bytes. `;base64` is what makes a payload readable. It is looked for at the
/// end of the metadata, ASCII case-insensitively and after spaces, the way a
/// browser parses the flag; parameters a real media type may carry
/// (`;charset=...`) are dropped at the first `;`, because none of them changes
/// which decoder reads the bytes. A body with no comma is malformed; a body
/// whose metadata does not end in `;base64` carries a URL-encoded payload,
/// which is refused by name rather than decoded: percent-decoding has to choose
/// what an unescaped `%`, a space or a `+` means, and base64 — what glTF
/// exporters write into a data URI — has none of those choices.
fn data_uri_parts(image: usize, body: &str) -> Result<(&str, &str), GlbError> {
    let Some((meta, payload)) = body.split_once(',') else {
        return Err(GlbError::ExternalUriData(image));
    };
    let meta = meta.trim_matches(|c: char| c <= ' ');
    let (mediatype, base64) = match meta.rfind(';') {
        Some(at) => {
            let flag = meta[at + 1..].trim_start_matches(' ');
            (&meta[..at], flag.eq_ignore_ascii_case("base64"))
        }
        None => (meta, false),
    };
    if !base64 {
        return Err(GlbError::ExternalUriDataEncoding(image));
    }
    let mediatype = mediatype
        .split(';')
        .next()
        .unwrap_or("")
        .trim_matches(|c: char| c <= ' ');
    let payload = payload.trim_matches(|c: char| c <= ' ');
    Ok((mediatype, payload))
}

/// The decoder a `data:` URI's own media type names. The type is lowered first
/// (MIME types are case-insensitive, and a browser lowercases a data URI's
/// type); `image/ktx2` keeps its own refusal so the reason is the missing
/// transcoder, and every other type this reader does not carry is refused by
/// name.
fn data_uri_mime(image: usize, mediatype: &str) -> Result<&'static str, GlbError> {
    match mediatype.to_ascii_lowercase().as_str() {
        "image/png" => Ok("image/png"),
        "image/jpeg" => Ok("image/jpeg"),
        "image/webp" => Ok("image/webp"),
        "image/avif" => Ok("image/avif"),
        "image/ktx2" => Err(GlbError::Ktx2NeedsTranscode(image)),
        other => Err(GlbError::UnsupportedMime(image, other.to_string())),
    }
}

/// The `mimeType` an `images[i]` entry declares, when it declares one this
/// reader decodes: `image/png`, `image/jpeg`, `image/webp` or
/// `image/avif`. `image/ktx2` is the KTX2 refusal, and any other value is
/// refused by name. `None` is the usual shape of a `uri` image, where the
/// bytes (or a data URI's own media type) decide.
fn image_mime(image: usize, entry: &Json) -> Result<Option<&'static str>, GlbError> {
    match entry.get("mimeType") {
        None => Ok(None),
        Some(Json::String(mime)) if mime == "image/png" => Ok(Some("image/png")),
        Some(Json::String(mime)) if mime == "image/jpeg" => Ok(Some("image/jpeg")),
        Some(Json::String(mime)) if mime == "image/webp" => Ok(Some("image/webp")),
        Some(Json::String(mime)) if mime == "image/avif" => Ok(Some("image/avif")),
        Some(Json::String(mime)) if mime == "image/ktx2" => {
            Err(GlbError::Ktx2NeedsTranscode(image))
        }
        Some(Json::String(mime)) => Err(GlbError::UnsupportedMime(image, mime.clone())),
        Some(_) => Err(GlbError::Malformed("image.mimeType")),
    }
}

/// One `data:` URI image, decoded in place: the payload bytes go through the
/// same four decoders an embedded or fetched image uses, and the sampler the
/// glb's `textures[i].sampler` names is kept. Nothing is fetched and no slot
/// is left pending.
///
/// The data URI's media type is the declaration — glTF says a data URI's
/// mediatype MUST match the encoded content — and it wins over the image's own
/// `mimeType`; when the URI writes none, the `images[i].mimeType` decides;
/// when neither is written, the decoded bytes are sniffed. A declaration is
/// honoured rather than sniffed over: a data URI that says `image/png` and
/// holds JPEG bytes fails in the PNG decoder, the rule a fetched file's
/// declared type follows. The payload is taken literally as base64 text, so a
/// hand-escaped payload fails by name ([`GlbError::ExternalUriDataBase64`])
/// rather than being sniffed, and a payload that starts like KTX2 is refused as
/// KTX2 before it is called an unknown format, the order the fetch path uses.
fn decode_data_uri(
    image: usize,
    body: &str,
    entry: &Json,
    sampler: Sampler,
) -> Result<Texture, GlbError> {
    let (mediatype, payload) = data_uri_parts(image, body)?;
    let mime = if mediatype.is_empty() {
        image_mime(image, entry)?
    } else {
        Some(data_uri_mime(image, mediatype)?)
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(payload)
        .map_err(|error| GlbError::ExternalUriDataBase64(image, error.to_string()))?;
    let (width, height, pixels) = match mime {
        Some(mime) => decode_image_bytes(image, mime, &bytes)?,
        None => {
            let mime = match sniff_image(&bytes) {
                Some(mime) => mime,
                None if bytes.starts_with(&KTX2_SIGNATURE) => {
                    return Err(GlbError::Ktx2NeedsTranscode(image));
                }
                None => return Err(GlbError::ExternalUriDataFormat(image)),
            };
            decode_image_bytes(image, mime, &bytes)?
        }
    };
    Ok(Texture {
        width,
        height,
        pixels,
        sampler,
    })
}

/// Which image a `textures[i]` entry draws: the extension that replaces the
/// image, or `source`.
///
/// glTF lets a texture carry extensions that name a different image than
/// `source` does, and this reader reads three:
///
/// - `EXT_texture_webp` — an image whose bytes are a WebP. This reader decodes
///   WebP, so the extension's `source` is the texture, whether or not a base
///   `source` is written beside it. The extension is read even when
///   `extensionsUsed` does not list it: glTF asks a writer to declare what it
///   used, and a file that forgot the declaration still means the same image.
/// - `KHR_texture_basisu` — an image whose bytes are Basis Universal (a
///   `.ktx2` container). This component has no ETC1S/UASTC transcoder and does
///   not ship one, so the texture is refused by name
///   ([`GlbError::BasisUniversalUnsupported`]) even when a base `source` is
///   written beside it: the base `source` is the picture for a loader that has
///   never heard of the extension, and silently drawing that lower-resolution
///   fallback would draw a different picture than the file's own texture with
///   nothing to say why.
/// - `EXT_texture_avif` — an image whose bytes are an AVIF (AV1 in an
///   ISO-BMFF container). This reader decodes AVIF (the component carries
///   `avif-rust`'s decoder), so the extension's `source` is the texture, and
///   the image goes to the AVIF decoder by its own `mimeType` or the sniffed
///   `ftyp` brand. A reader that ignored the extension would draw the base
///   `source` fallback, which is a different picture; the extension is
///   followed for the same reason as `KHR_texture_basisu`'s, but the image it
///   names is decodable here.
/// - when a texture carries several, `EXT_texture_webp` wins, then
///   `EXT_texture_avif`; `KHR_texture_basisu` still answers before
///   `EXT_texture_avif` because its image is the one this reader cannot
///   decode, so a file carrying both is refused for the basisu reason rather
///   than silently drawing the AVIF. The order the JSON object writes its keys
///   in is no priority.
/// - no extension and no `source` — [`GlbError::ImageSource`], as before.
///
/// The extension only names the image; the image's own `mimeType` (or a
/// fetched file's bytes, or a data URI's media type) still decides the decoder,
/// so an extension naming a PNG decodes as PNG. A value that is the wrong shape
/// is `Malformed` rather than ignored: `texture.extensions` must be an
/// object when it is there, and so must the extension objects.
fn texture_image_index(texture: &Json, texture_index: usize) -> Result<usize, GlbError> {
    let extensions = match texture.get("extensions") {
        None => {
            return index_of(texture, "source", "texture.source")?
                .ok_or(GlbError::ImageSource(texture_index));
        }
        Some(extensions @ Json::Object(_)) => extensions,
        Some(_) => return Err(GlbError::Malformed("texture.extensions")),
    };
    match extensions.get("EXT_texture_webp") {
        Some(webp @ Json::Object(_)) => {
            return index_of(webp, "source", "EXT_texture_webp.source")?
                .ok_or(GlbError::ImageSource(texture_index));
        }
        Some(_) => return Err(GlbError::Malformed("EXT_texture_webp")),
        None => {}
    }
    match extensions.get("KHR_texture_basisu") {
        Some(basisu @ Json::Object(_)) => {
            let image = index_of(basisu, "source", "KHR_texture_basisu.source")?
                .ok_or(GlbError::ImageSource(texture_index))?;
            return Err(GlbError::BasisUniversalUnsupported(texture_index, image));
        }
        Some(_) => return Err(GlbError::Malformed("KHR_texture_basisu")),
        None => {}
    }
    match extensions.get("EXT_texture_avif") {
        Some(avif @ Json::Object(_)) => {
            return index_of(avif, "source", "EXT_texture_avif.source")?
                .ok_or(GlbError::ImageSource(texture_index));
        }
        Some(_) => return Err(GlbError::Malformed("EXT_texture_avif")),
        None => {}
    }
    index_of(texture, "source", "texture.source")?.ok_or(GlbError::ImageSource(texture_index))
}

/// One texture reference of the material: its `index`, its `texCoord` (only 0
/// is read), the image the texture names — its `EXT_texture_webp` source when
/// the extension is present, otherwise `source` (see [`texture_image_index`]) —
/// decoded to RGBA8 when embedded, decoded in place when the image is a
/// `data:` URI (RFC 2397's base64 payload; see [`decode_data_uri`]), or recorded
/// as a relative `uri` when the image is a file beside the glb — and the
/// sampler that reads it. `slot` names the field in the refusals — every slot
/// goes through this one chain, so a file that breaks it is refused with the
/// field that named it.
///
/// The sampler is read before the image branch: it lives in the glb's JSON,
/// not in the image bytes, so an external image keeps it until the fetched file
/// is decoded (`install_external_images`), and a data URI's decode keeps it too.
fn read_texture_slot(
    json: &Json,
    bin: &[u8],
    reference: &Json,
    material: usize,
    slot: &'static str,
    tex_coord_name: &'static str,
    has_uv: bool,
) -> Result<SlotTexture, GlbError> {
    let texture_index = reference
        .get("index")
        .and_then(Json::as_usize)
        .ok_or(GlbError::TextureIndex(material, slot))?;
    if !has_uv {
        return Err(GlbError::TextureWithoutUv(slot));
    }
    // glTF lets a texture name a UV set; this reader carries TEXCOORD_0 only,
    // so a material asking for another one is refused rather than sampled from
    // the wrong coordinates.
    if let Some(set) = index_of(reference, "texCoord", tex_coord_name)?
        && set != 0
    {
        return Err(GlbError::TexCoordSet(material, slot, set));
    }
    let texture = json
        .get("textures")
        .and_then(|textures| textures.at(texture_index))
        .ok_or(GlbError::TextureMissing(material, texture_index))?;
    let image_index = texture_image_index(texture, texture_index)?;
    let image = json
        .get("images")
        .and_then(|images| images.at(image_index))
        .ok_or(GlbError::ImageMissing(texture_index, image_index))?;
    let sampler = read_sampler(json, texture_index, texture)?;
    let uri = match image.get("uri") {
        Some(Json::String(uri)) => Some(uri.as_str()),
        Some(_) => return Err(GlbError::Malformed("image.uri")),
        None => None,
    };
    let view_index = index_of(image, "bufferView", "image.bufferView")?;
    // glTF says an image is either a bufferView or a uri (`oneOf`); a file
    // that writes both is read as the embedded image, the order three.js's
    // loader checks, and the uri is then neither recorded nor fetched.
    if let (Some(uri), None) = (uri, view_index) {
        let normalised = normalise_external_uri(uri)?;
        // A data URI's bytes are in the file: decode it here, fill the slot and
        // never hand it to the fetch chain.
        if let Some(body) = data_uri_body(&normalised) {
            let texture = decode_data_uri(image_index, body, image, sampler)?;
            return Ok(SlotTexture::Embedded(texture));
        }
        let uri = check_external_uri(image_index, &normalised)?;
        let mime = image_mime(image_index, image)?;
        return Ok(SlotTexture::External {
            image: image_index,
            uri,
            mime,
            sampler,
        });
    }
    let mime = match image.get("mimeType") {
        Some(Json::String(mime)) => mime.as_str(),
        _ => "",
    };
    if mime == "image/ktx2" {
        return Err(GlbError::Ktx2NeedsTranscode(image_index));
    }
    if mime != "image/png" && mime != "image/jpeg" && mime != "image/webp" && mime != "image/avif" {
        return Err(GlbError::UnsupportedMime(image_index, mime.to_owned()));
    }
    let view_index = view_index.ok_or(GlbError::ImageWithoutData(image_index))?;
    let image_data = image_bytes(json, bin, image_index, view_index)?;
    let (width, height, pixels) = decode_image_bytes(image_index, mime, image_data)?;
    Ok(SlotTexture::Embedded(Texture {
        width,
        height,
        pixels,
        sampler,
    }))
}

/// A factor array of `N` finite numbers: `baseColorFactor` (four, glTF's
/// linear RGBA), `emissiveFactor` (three, glTF's linear RGB).
///
/// A field that is present but is not an `N`-number array is `Malformed`
/// rather than read as the default: a typo in the file would then draw white
/// where the file meant a colour, and nothing would say so. The numbers are
/// taken as written — glTF's schema says each lies in `0..=1`, and this reader
/// passes the values to the shader the way the reference loaders do instead
/// of clamping a file that says otherwise.
fn read_factor_array<const N: usize>(
    value: &Json,
    name: &'static str,
) -> Result<[f32; N], GlbError> {
    let Json::Array(items) = value else {
        return Err(GlbError::Malformed(name));
    };
    if items.len() != N {
        return Err(GlbError::Malformed(name));
    }
    let mut factor = [0.0f32; N];
    for (slot, item) in items.iter().enumerate() {
        let Json::Number(number) = item else {
            return Err(GlbError::Malformed(name));
        };
        let number = *number as f32;
        if !number.is_finite() {
            return Err(GlbError::Malformed(name));
        }
        factor[slot] = number;
    }
    Ok(factor)
}

/// One optional factor member of a JSON object: `Ok(None)` when the object or
/// the key is absent, so the caller takes glTF's default, and `Ok(Some(x))`
/// when the key holds a finite number. A field that is present and is anything
/// else — a string, `null`, a non-finite number — is `Malformed` rather than
/// read as the default, for the reason [`read_factor_array`] gives.
fn number_of(node: Option<&Json>, key: &str, name: &'static str) -> Result<Option<f32>, GlbError> {
    let Some(node) = node else {
        return Ok(None);
    };
    match node.get(key) {
        None => Ok(None),
        Some(Json::Number(number)) => {
            let number = *number as f32;
            if number.is_finite() {
                Ok(Some(number))
            } else {
                Err(GlbError::Malformed(name))
            }
        }
        Some(_) => Err(GlbError::Malformed(name)),
    }
}

/// An image's bytes: its bufferView, which is a byte range of the one BIN chunk
/// a glb carries. No accessor stands in front of an image, so this is the plain
/// `byteOffset` / `byteLength` pair.
fn image_bytes<'a>(
    json: &Json,
    bin: &'a [u8],
    image: usize,
    view_index: usize,
) -> Result<&'a [u8], GlbError> {
    let view = json
        .get("bufferViews")
        .and_then(|views| views.at(view_index))
        .ok_or(GlbError::ImageView(image, view_index))?;
    let offset = view.get("byteOffset").and_then(Json::as_usize).unwrap_or(0);
    let length = view.get("byteLength").and_then(Json::as_usize).unwrap_or(0);
    let end = offset.saturating_add(length);
    if end > bin.len() {
        return Err(GlbError::ImageBuffer(image, end, bin.len()));
    }
    Ok(&bin[offset..end])
}

/// A JSON number as an integer, when it is one: a filter or wrap is written as
/// an integer constant, and `as usize` would accept 10497.5 as 10497.
fn integer(value: f64) -> Option<i64> {
    if value.is_finite() && value.fract() == 0.0 && value.abs() <= 9.0e15 {
        Some(value as i64)
    } else {
        None
    }
}

/// One optional integer member of a JSON object: `Ok(None)` when the key is
/// absent, so the caller takes its default, and `Ok(Some(index))` when it is a
/// non-negative integer. A field that is present and is anything else — a
/// fractional number, a negative one, a string, `null` — is a malformed file
/// this reader refuses by name, not a missing field to fill with a default.
fn index_of(node: &Json, key: &str, name: &'static str) -> Result<Option<usize>, GlbError> {
    match node.get(key) {
        None => Ok(None),
        Some(Json::Number(number)) => integer(*number)
            .and_then(|value| usize::try_from(value).ok())
            .map(Some)
            .ok_or(GlbError::Malformed(name)),
        Some(_) => Err(GlbError::Malformed(name)),
    }
}

/// The sampler a texture names, with the specification's defaults for every
/// field it leaves out ([`Sampler::default`]) and a refusal by name for a wrap
/// or filter this reader does not implement.
///
/// `MIRRORED_REPEAT` (33648) is refused, not approximated: the WIT
/// `tex-parameter-i` passes any `s32` the host's GL accepts, so the value would
/// reach the context — but nothing in this repository's fixtures uses it, and a
/// mode no test renders is a mode nobody would notice going wrong.
fn read_sampler(json: &Json, texture: usize, texture_json: &Json) -> Result<Sampler, GlbError> {
    let mut sampler = Sampler::default();
    let Some(index) = index_of(texture_json, "sampler", "texture.sampler")? else {
        return Ok(sampler);
    };
    let node = json
        .get("samplers")
        .and_then(|samplers| samplers.at(index))
        .ok_or(GlbError::SamplerMissing(texture, index))?;
    let field = |key: &str, name: &'static str| -> Result<Option<f64>, GlbError> {
        match node.get(key) {
            None => Ok(None),
            Some(Json::Number(number)) => Ok(Some(*number)),
            Some(_) => Err(GlbError::Malformed(name)),
        }
    };
    if let Some(value) = field("wrapS", "sampler.wrapS")? {
        sampler.wrap_s = match integer(value) {
            Some(10497) => Wrap::Repeat,
            Some(33071) => Wrap::ClampToEdge,
            _ => return Err(GlbError::UnsupportedWrap(index, value)),
        };
    }
    if let Some(value) = field("wrapT", "sampler.wrapT")? {
        sampler.wrap_t = match integer(value) {
            Some(10497) => Wrap::Repeat,
            Some(33071) => Wrap::ClampToEdge,
            _ => return Err(GlbError::UnsupportedWrap(index, value)),
        };
    }
    if let Some(value) = field("magFilter", "sampler.magFilter")? {
        sampler.mag_filter = match integer(value) {
            Some(9728) => Filter::Nearest,
            Some(9729) => Filter::Linear,
            _ => return Err(GlbError::UnsupportedFilter(index, "magFilter", value)),
        };
    }
    if let Some(value) = field("minFilter", "sampler.minFilter")? {
        sampler.min_filter = match integer(value) {
            Some(9728) => MinFilter::Nearest,
            Some(9729) => MinFilter::Linear,
            Some(9984) => MinFilter::NearestMipmapNearest,
            Some(9985) => MinFilter::LinearMipmapNearest,
            Some(9986) => MinFilter::NearestMipmapLinear,
            Some(9987) => MinFilter::LinearMipmapLinear,
            _ => return Err(GlbError::UnsupportedFilter(index, "minFilter", value)),
        };
    }
    Ok(sampler)
}

/// What this reader takes from a PNG's own header before handing the bytes to
/// [`minipng`]: the two sides and the interlace method.
///
/// minipng's own header exposes the sides but not the interlace byte (it
/// refuses an interlaced file inside `decode_png`), and the size budget has to
/// be answered before a buffer is allocated — so the IHDR is read here,
/// directly.
struct PngIhdr {
    width: u32,
    height: u32,
    interlace: u8,
}

fn png_ihdr(image: usize, bytes: &[u8]) -> Result<PngIhdr, GlbError> {
    if bytes.len() < 8 || bytes[..8] != PNG_SIGNATURE {
        let mut seen = [0u8; 4];
        let known = 4.min(bytes.len());
        seen[..known].copy_from_slice(&bytes[..known]);
        return Err(GlbError::NotPng(image, seen));
    }
    // IHDR is the first chunk: four bytes of length, the type, then thirteen
    // bytes of data — width, height, bit depth, colour type, compression, the
    // filter method, and the interlace method at offset 28.
    if bytes.len() < 29 || &bytes[12..16] != b"IHDR" {
        return Err(GlbError::Png(
            image,
            "no IHDR at the start of the file".into(),
        ));
    }
    Ok(PngIhdr {
        width: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        height: u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]),
        interlace: bytes[28],
    })
}

/// The RGBA8 length self-check: `width * height * 4` bytes, one byte a channel.
///
/// minipng documents that `pixels()` after `convert_to_rgba8bpc()` is exactly
/// that long; this is the one place the shape this reader hands `texImage2D`
/// is pinned, so a decoder that answered a different layout fails here instead
/// of uploading too few bytes to the GPU.
fn rgba8_len_checked(
    image: usize,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
) -> Result<Vec<u8>, GlbError> {
    let want = width as usize * height as usize * 4;
    if pixels.len() != want {
        return Err(GlbError::ImageLength(
            image,
            pixels.len(),
            width,
            height,
            want,
        ));
    }
    Ok(pixels)
}

/// Decode one embedded PNG to RGBA8.
///
/// The IHDR is read first — a non-PNG, a missing IHDR, an interlaced file or a
/// side past [`MAX_TEXTURE`] is refused by name before anything is allocated —
/// then minipng decompresses the image and widens it to four eight-bit
/// channels. Chunk CRCs and the zlib Adler-32 are not checked: minipng does not
/// check them by default (its `adler` feature would, and this crate does not
/// enable it), so an image corrupted in a way that still decodes reaches the
/// GPU as whatever it decodes to.
fn decode_png_rgba8(image: usize, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), GlbError> {
    let ihdr = png_ihdr(image, bytes)?;
    if ihdr.interlace != 0 {
        return Err(GlbError::Interlaced(image));
    }
    if ihdr.width > MAX_TEXTURE || ihdr.height > MAX_TEXTURE {
        return Err(GlbError::TooLargeImage(
            image,
            ihdr.width,
            ihdr.height,
            MAX_TEXTURE,
        ));
    }
    let header = minipng::decode_png_header(bytes)
        .map_err(|error| GlbError::Png(image, error.to_string()))?;
    if header.width() != ihdr.width || header.height() != ihdr.height {
        return Err(GlbError::Png(
            image,
            format!(
                "IHDR is {}x{}, the decoder read {}x{}",
                ihdr.width,
                ihdr.height,
                header.width(),
                header.height()
            ),
        ));
    }
    let mut buffer = vec![0u8; header.required_bytes_rgba8bpc()];
    let mut data = minipng::decode_png(bytes, &mut buffer)
        .map_err(|error| GlbError::Png(image, error.to_string()))?;
    data.convert_to_rgba8bpc()
        .map_err(|error| GlbError::Png(image, error.to_string()))?;
    let pixels = rgba8_len_checked(image, ihdr.width, ihdr.height, data.pixels().to_vec())?;
    Ok((ihdr.width, ihdr.height, pixels))
}

/// Decode one embedded JPEG to RGBA8.
///
/// The headers are read first — a non-JPEG, a truncated file, or a side past
/// [`MAX_TEXTURE`] is refused by name before the pixel buffer is allocated —
/// then the image is decoded and the decoder's RGB8 output is widened to RGBA8
/// with an opaque alpha. A JPEG writes its rows top-down like a PNG, so the
/// byte order [`Texture`] documents is unchanged.
///
/// zune-jpeg hands back RGB8 for every input colourspace this reader admits: a
/// Y'CbCr image through its colour transform, a grey image with the luma
/// repeated on R, G and B, and a CMYK/YCCK image converted to RGB by the
/// decoder itself (`zune-jpeg`'s `worker.rs` colour-conversion table). Thus
/// grey and CMYK are **converted, not refused**: a file whose only unusual
/// property is its colourspace still draws. Both baseline and progressive
/// Huffman streams decode; JPEG has no interlace flag as PNG Adam7 does, so
/// [`GlbError::Interlaced`] has no counterpart here.
fn decode_jpeg_rgba8(image: usize, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), GlbError> {
    // zune-jpeg's byte reader needs a buffer positioned by `Seek` (`&[u8]`
    // alone is not one); a cursor over the glb's slice borrows the bytes, so
    // nothing is copied before the decoder writes its own one-image output.
    let mut decoder = zune_jpeg::JpegDecoder::new(std::io::Cursor::new(bytes));
    decoder
        .decode_headers()
        .map_err(|error| GlbError::Jpeg(image, error.to_string()))?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| GlbError::Jpeg(image, "the headers yielded no dimensions".into()))?;
    let (width, height) = (width as u32, height as u32);
    if width > MAX_TEXTURE || height > MAX_TEXTURE {
        return Err(GlbError::TooLargeImage(image, width, height, MAX_TEXTURE));
    }
    let rgb = decoder
        .decode()
        .map_err(|error| GlbError::Jpeg(image, error.to_string()))?;
    let want_rgb = width as usize * height as usize * 3;
    if rgb.len() != want_rgb {
        return Err(GlbError::JpegLength(
            image,
            rgb.len(),
            width,
            height,
            want_rgb,
        ));
    }
    let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
    for texel in rgb.as_chunks::<3>().0 {
        pixels.extend_from_slice(texel);
        pixels.push(255);
    }
    let pixels = rgba8_len_checked(image, width, height, pixels)?;
    Ok((width, height, pixels))
}

/// Decode one embedded WebP to RGBA8.
///
/// A thin wrapper over [`decode_webp_rgba8_with`] using the ordinary
/// `vec![0u8; size]` allocator. The seam exists so a host test can hand in a
/// recording allocator and pin that the refusals happen before a byte is
/// allocated; production behaviour is the plain allocation.
fn decode_webp_rgba8(image: usize, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), GlbError> {
    decode_webp_rgba8_with(image, bytes, |size| vec![0u8; size])
}

/// Decode one embedded WebP to RGBA8, taking the pixel buffer from `allocate`.
///
/// The headers are read first (`image_webp::WebPDecoder::new`) — a non-WebP, a
/// truncated file or an unknown chunk is refused under [`GlbError::Webp`] — and
/// then, before `allocate` is called, an animation and a side past
/// [`MAX_TEXTURE`] are refused by name. A texture is one still image: an
/// animated file (`VP8X` + `ANIM`) has no frame a glTF image means, so it is
/// refused rather than silently drawn as its first frame.
///
/// A still image is decoded to RGBA8. `image-webp` hands RGBA8 when the file has
/// an alpha channel (lossless VP8L with alpha, or lossy VP8 behind an `ALPH`
/// chunk) and RGB8 when it has none; the RGB8 case is widened with an opaque
/// alpha, the way [`decode_jpeg_rgba8`] widens zune-jpeg's. Both the lossless
/// (VP8L) and the lossy (VP8) bitstreams decode; the reader does not choose
/// between them. Rows arrive top-down, as [`Texture`] documents.
///
/// The allocator is a parameter, not a `vec![]` in the body, because the order
/// of "refuse" against "allocate" is otherwise unobservable: hoisting the
/// allocation above the checks (mutation B03b) still answers the same
/// [`GlbError::TooLargeImage`], so a test that only compares the error cannot
/// tell the two apart. `a_webp_refusal_happens_before_the_pixel_buffer_is_allocated`
/// records the calls.
fn decode_webp_rgba8_with<F>(
    image: usize,
    bytes: &[u8],
    allocate: F,
) -> Result<(u32, u32, Vec<u8>), GlbError>
where
    F: FnOnce(usize) -> Vec<u8>,
{
    let mut decoder = image_webp::WebPDecoder::new(std::io::Cursor::new(bytes))
        .map_err(|error| GlbError::Webp(image, error.to_string()))?;
    let (width, height) = decoder.dimensions();
    if width > MAX_TEXTURE || height > MAX_TEXTURE {
        return Err(GlbError::TooLargeImage(image, width, height, MAX_TEXTURE));
    }
    if decoder.is_animated() {
        return Err(GlbError::Webp(
            image,
            format!(
                "the file is an animation ({} frames); a texture is one still image",
                decoder.num_frames()
            ),
        ));
    }
    // The size the decoder will write, from its own header: the buffer has to
    // match it exactly (`read_image` refuses anything else).
    let size = decoder.output_buffer_size().ok_or_else(|| {
        GlbError::Webp(image, "the image's byte size overflows this target".into())
    })?;
    let mut buffer = allocate(size);
    decoder
        .read_image(&mut buffer)
        .map_err(|error| GlbError::Webp(image, error.to_string()))?;
    let pixels = if decoder.has_alpha() {
        buffer
    } else {
        let mut pixels = Vec::with_capacity(width as usize * height as usize * 4);
        for texel in buffer.as_chunks::<3>().0 {
            pixels.extend_from_slice(texel);
            pixels.push(255);
        }
        pixels
    };
    let pixels = rgba8_len_checked(image, width, height, pixels)?;
    Ok((width, height, pixels))
}

/// Decode one embedded AVIF to RGBA8.
///
/// The container is read first: `avif_rust::container::parse_avif` gives the
/// ISO-BMFF `ispe` extent, so a side past [`MAX_TEXTURE`] is refused by name
/// before the AV1 decoder allocates its planes — the order the PNG and WebP
/// decoders keep. A file whose container does not parse (or whose properties
/// carry no extent) is not refused here: `avif_rust::image_from_bytes` answers
/// with its own reason under [`GlbError::Avif`], naming what in the bitstream
/// was not read. After the decode the extent is checked again, because a grid
/// image composes tiles whose individual extents can each be inside the budget
/// while their composition is not.
///
/// `avif-rust` returns RGBA8 with an opaque alpha for an image without an alpha
/// auxiliary, rows top-down as [`Texture`] documents. It is an experimental
/// decoder, not bit-exact with dav1d: the tests pin its decoded texels instead
/// of a reference decoder's, and the decoder's own suite is what compares it to
/// the FFmpeg oracle.
fn decode_avif_rgba8(image: usize, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), GlbError> {
    if let Ok(info) = avif_rust::container::parse_avif(bytes)
        && let (Some(width), Some(height)) = (info.width, info.height)
        && (width > MAX_TEXTURE || height > MAX_TEXTURE)
    {
        return Err(GlbError::TooLargeImage(image, width, height, MAX_TEXTURE));
    }
    let decoded = avif_rust::image_from_bytes(bytes)
        .map_err(|error| GlbError::Avif(image, error.to_string()))?;
    let width = u32::try_from(decoded.width)
        .map_err(|_| GlbError::Avif(image, "the width does not fit a u32".into()))?;
    let height = u32::try_from(decoded.height)
        .map_err(|_| GlbError::Avif(image, "the height does not fit a u32".into()))?;
    check_decoded_extent(image, width, height)?;
    let pixels = rgba8_len_checked(image, width, height, decoded.rgba)?;
    Ok((width, height, pixels))
}

/// The decode-time extent check. The container's `ispe` is the cheap pre-decode
/// refusal, but a grid image has no `ispe` of its own — its size only exists
/// after composition — so the decoded dimensions get the same budget.
///
/// MUT:avif-decoded-extent-unchecked -- dropping this call lets a grid image
/// past MAX_TEXTURE through with its pixels allocated; the grid case below is
/// the one witness.
fn check_decoded_extent(image: usize, width: u32, height: u32) -> Result<(), GlbError> {
    if width > MAX_TEXTURE || height > MAX_TEXTURE {
        return Err(GlbError::TooLargeImage(image, width, height, MAX_TEXTURE));
    }
    Ok(())
}

/// The node that draws `mesh`: its index and its JSON. The first one, when a
/// file names more than one (this reader draws one primitive of one mesh).
fn mesh_node(json: &Json, mesh: usize) -> Option<(usize, &Json)> {
    let Json::Array(nodes) = json.get("nodes")? else {
        return None;
    };
    nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.get("mesh").and_then(Json::as_usize) == Some(mesh))
}

/// The skin that poses mesh 0, from a parsed glb: the `skins` entry the node
/// drawing that mesh names, its joint nodes, its inverse bind matrices, and the
/// file's whole node tree (so `skin` can compose each joint's global
/// transform).
///
/// `None` when the node drawing mesh 0 names no skin, or no node draws it.
/// `skins[].skeleton` is not read — it names a root for tools and changes no
/// transform — and an omitted `inverseBindMatrices` is read as the
/// specification says, one identity matrix per joint.
pub fn read_skin(json: &Json, bin: &[u8]) -> Result<Option<Skin>, GlbError> {
    let Some((_, node)) = mesh_node(json, 0) else {
        return Ok(None);
    };
    let Some(skin_index) = node.get("skin").and_then(Json::as_usize) else {
        return Ok(None);
    };
    let skin = json
        .get("skins")
        .and_then(|skins| skins.at(skin_index))
        .ok_or(GlbError::SkinMissing(skin_index))?;
    let nodes = read_nodes(json)?;
    let joints = match skin.get("joints") {
        Some(Json::Array(items)) => items
            .iter()
            .map(Json::as_usize)
            .collect::<Option<Vec<usize>>>()
            .ok_or(GlbError::JointIndexList)?,
        _ => return Err(GlbError::JointIndexList),
    };
    for &joint in &joints {
        if joint >= nodes.len() {
            return Err(GlbError::SkinNode(skin_index, joint));
        }
    }
    let inverse_bind_matrices = match skin.get("inverseBindMatrices").and_then(Json::as_usize) {
        Some(accessor) => read_mat4(view(bin, json, accessor)?.0),
        None => vec![Mat4::IDENTITY; joints.len()],
    };
    if inverse_bind_matrices.len() != joints.len() {
        return Err(GlbError::InverseBindCount(
            inverse_bind_matrices.len(),
            joints.len(),
        ));
    }
    Ok(Some(Skin {
        joints,
        inverse_bind_matrices,
        nodes,
    }))
}

/// Every node of the file's scene graph, in the file's order: an index a
/// `joints` list or a `children` list names is an index here.
fn read_nodes(json: &Json) -> Result<Vec<Node>, GlbError> {
    let nodes = match json.get("nodes") {
        Some(Json::Array(items)) => items,
        _ => return Ok(Vec::new()),
    };
    let mut out = Vec::with_capacity(nodes.len());
    for (index, node) in nodes.iter().enumerate() {
        let name = match node.get("name") {
            Some(Json::String(text)) => Some(text.clone()),
            _ => None,
        };
        let children = match node.get("children") {
            Some(Json::Array(list)) => list.iter().filter_map(Json::as_usize).collect(),
            _ => Vec::new(),
        };
        let local = match node.get("matrix") {
            Some(Json::Array(values)) => {
                if values.len() != 16 {
                    return Err(GlbError::NodeMatrix(index, values.len()));
                }
                Local::Matrix(mat4_of(values))
            }
            Some(_) => return Err(GlbError::NodeMatrix(index, 0)),
            None => Local::Trs {
                translation: f32_list(node, "translation", [0.0; 3]),
                rotation: f32_list(node, "rotation", [0.0, 0.0, 0.0, 1.0]),
                scale: f32_list(node, "scale", [1.0; 3]),
            },
        };
        out.push(Node {
            name,
            children,
            local,
        });
    }
    Ok(out)
}

/// Read every `animations[]` entry the file carries.
///
/// What is read: each clip's `name` (absent or empty → unnamed, which no
/// document can choose), its `channels[]` — `target.node` resolved to the
/// glTF node's name (or `#<index>` for a node the file does not name) and
/// `target.path` ∈ translation / rotation / scale / weights — and the sampler a
/// channel names by `channel.sampler` (`input` = seconds, `output` = values,
/// `interpolation` = LINEAR by default, STEP or CUBICSPLINE). What is refused
/// by name: any other path or interpolation, a channel whose node or sampler
/// does not exist, a sampler whose input is not SCALAR f32, whose times are
/// empty or not strictly increasing, whose output width is not VEC3 f32 for
/// translation and scale, VEC4 f32 for rotation, or SCALAR f32 for weights, a
/// weights channel whose node does not draw mesh 0 or whose mesh carries no
/// targets this reader weighs (more than `MAX_MORPH` or none), two weights
/// channels on one node, a value count that is not one row a key (three for
/// CUBICSPLINE), and two clips with the same name — a name that picked one of
/// two would be a coin toss.
///
/// `weights` reads the flat SCALAR list as one row per key of `width` numbers
/// (the mesh's target count); a CUBICSPLINE weights list is three such rows a
/// key — in-tangent, value, out-tangent — in the order glTF writes them (the
/// whole block a key, not a transposed layout: bevy's
/// `WideCubicKeyframeCurve` divides the flat list by three times the key count
/// for the same reason, `bevy_animation-0.20.1/src/gltf_curves.rs:337-364`).
///
/// A file with no `animations` key reads no clips; a clip with no `channels`
/// (or an empty list) is kept and poses nothing. A rotation's four numbers
/// stay in glTF's `(x, y, z, w)` order — the order `Node`'s `rotation`,
/// `tracks::Pose::orientation` and `math::Mat4::trs` all use. A VEC3 row and a
/// weights row shorter than four are stored with zeros in the slots past
/// `width`.
pub fn read_animations(json: &Json, bin: &[u8]) -> Result<Vec<Clip>, GlbError> {
    let animations = match json.get("animations") {
        None => return Ok(Vec::new()),
        Some(Json::Array(items)) => items,
        Some(_) => return Err(GlbError::Malformed("animations")),
    };
    let nodes = read_nodes(json)?;
    let mut clips: Vec<Clip> = Vec::with_capacity(animations.len());
    for (animation, clip_json) in animations.iter().enumerate() {
        if !matches!(clip_json, Json::Object(_)) {
            return Err(GlbError::Malformed("animations[]"));
        }
        // A name the file writes is taken as written: a present-but-malformed
        // one (a number, say) is refused by name rather than read as an
        // anonymous clip, which would silently make the clip unchoosable by
        // `animation = ".."`.
        //
        // MUT:clip-name-shape-defaulted — reading a number name as anonymous
        // reds `a_malformed_clip_name_is_refused_by_name`.
        let name = match clip_json.get("name") {
            None | Some(Json::Null) => None,
            Some(Json::String(text)) if !text.is_empty() => Some(text.clone()),
            Some(_) => return Err(GlbError::Malformed("animation.name")),
        };
        if let Some(name) = &name
            && clips
                .iter()
                .any(|clip| clip.name.as_deref() == Some(name.as_str()))
        {
            return Err(GlbError::DuplicateClip(name.clone()));
        }
        let channels_json = match clip_json.get("channels") {
            None => &[][..],
            Some(Json::Array(items)) => items.as_slice(),
            Some(_) => return Err(GlbError::Malformed("animation.channels")),
        };
        let mut channels = Vec::with_capacity(channels_json.len());
        // The node whose weights a channel in THIS clip already drives: one
        // mesh has one weight set, so a second channel on the same node is a
        // file whose two answers would overwrite each other silently.
        let mut weights_target: Option<usize> = None;
        for (channel, channel_json) in channels_json.iter().enumerate() {
            let sampler_index = index_of(channel_json, "sampler", "channel.sampler")?
                .ok_or(GlbError::Malformed("channel.sampler"))?;
            let target = channel_json
                .get("target")
                .ok_or(GlbError::Malformed("channel.target"))?;
            let node_index = index_of(target, "node", "channel.target.node")?
                .ok_or(GlbError::Malformed("channel.target.node"))?;
            let Some(node) = nodes.get(node_index) else {
                return Err(GlbError::ClipNode(
                    animation,
                    channel,
                    node_index,
                    nodes.len(),
                ));
            };
            let target_key = match node.name.as_deref() {
                Some(name) if !name.is_empty() => name.to_owned(),
                _ => format!("#{node_index}"),
            };
            let path = match target.get("path") {
                Some(Json::String(path)) if path == "translation" => ChannelPath::Translation,
                Some(Json::String(path)) if path == "rotation" => ChannelPath::Rotation,
                Some(Json::String(path)) if path == "scale" => ChannelPath::Scale,
                Some(Json::String(path)) if path == "weights" => ChannelPath::Weights,
                Some(Json::String(path)) => {
                    return Err(GlbError::ClipPath(animation, channel, path.clone()));
                }
                _ => return Err(GlbError::ClipPath(animation, channel, String::new())),
            };
            let sampler = clip_json
                .get("samplers")
                .and_then(|samplers| samplers.at(sampler_index))
                .ok_or(GlbError::ClipSampler(animation, channel, sampler_index))?;
            let interpolation = match sampler.get("interpolation") {
                None => Interpolation::Linear,
                Some(Json::String(name)) if name == "LINEAR" => Interpolation::Linear,
                Some(Json::String(name)) if name == "STEP" => Interpolation::Step,
                Some(Json::String(name)) if name == "CUBICSPLINE" => Interpolation::CubicSpline,
                Some(Json::String(name)) => {
                    return Err(GlbError::ClipInterpolation(
                        animation,
                        sampler_index,
                        name.clone(),
                    ));
                }
                Some(_) => return Err(GlbError::Malformed("sampler.interpolation")),
            };
            let input = index_of(sampler, "input", "sampler.input")?
                .ok_or(GlbError::Malformed("sampler.input"))?;
            let output = index_of(sampler, "output", "sampler.output")?
                .ok_or(GlbError::Malformed("sampler.output"))?;
            let (input_component, input_kind) = declared(json, input)?;
            if (input_component, input_kind.as_str()) != (5126, "SCALAR") {
                return Err(GlbError::ClipInput(
                    animation,
                    channel,
                    format!("{input_kind} {input_component}"),
                ));
            }
            let times = read_f32(view(bin, json, input)?.0);
            let declared_keys = accessor_count(json, input);
            if times.len() != declared_keys {
                return Err(GlbError::ClipKeyCount(
                    animation,
                    channel,
                    times.len(),
                    declared_keys,
                ));
            }
            if times.is_empty() {
                return Err(GlbError::ClipEmpty(animation, channel));
            }
            // Strictly increasing and finite: a repeated time divides by zero
            // and a NaN compares false against everything.
            for (key, &time) in times.iter().enumerate() {
                let previous = key.checked_sub(1).map(|at| times[at]);
                let out_of_order =
                    !time.is_finite() || previous.is_some_and(|before| time <= before);
                if out_of_order {
                    return Err(GlbError::ClipTimes(
                        animation,
                        channel,
                        key,
                        time,
                        previous.unwrap_or(time),
                    ));
                }
            }
            // The width of one output row, resolved before the bytes are read:
            // a weights channel's width IS the mesh's morph-target count, and
            // the node it names has to be the one drawing mesh 0.
            let width = match path {
                ChannelPath::Translation | ChannelPath::Scale => 3,
                ChannelPath::Rotation => 4,
                ChannelPath::Weights => {
                    if weights_target.is_some_and(|first| first == node_index) {
                        return Err(GlbError::DuplicateWeights(animation, node_index));
                    }
                    weights_target = Some(node_index);
                    weights_width(json, node_index, animation, channel)?
                }
            };
            let (output_component, output_kind) = declared(json, output)?;
            let values: Vec<[f32; 4]> = match path {
                ChannelPath::Rotation => {
                    if (output_component, output_kind.as_str()) != (5126, "VEC4") {
                        return Err(GlbError::ClipOutput(
                            animation,
                            channel,
                            path.name(),
                            format!("{output_kind} {output_component}"),
                        ));
                    }
                    read_f32x4(view(bin, json, output)?.0)
                }
                ChannelPath::Weights => {
                    if (output_component, output_kind.as_str()) != (5126, "SCALAR") {
                        return Err(GlbError::ClipOutput(
                            animation,
                            channel,
                            path.name(),
                            format!("{output_kind} {output_component}"),
                        ));
                    }
                    // One flat SCALAR list, cut into blocks of `width`: glTF
                    // writes the weights of one key together, and for
                    // CUBICSPLINE writes three such blocks a key.
                    let flat = read_f32(view(bin, json, output)?.0);
                    if !flat.len().is_multiple_of(width) {
                        return Err(GlbError::ClipWeightsCount(
                            animation,
                            channel,
                            flat.len(),
                            width,
                        ));
                    }
                    flat.chunks_exact(width)
                        .map(|block| {
                            let mut row = [0.0f32; 4];
                            row[..width].copy_from_slice(block);
                            row
                        })
                        .collect()
                }
                _ => {
                    if (output_component, output_kind.as_str()) != (5126, "VEC3") {
                        return Err(GlbError::ClipOutput(
                            animation,
                            channel,
                            path.name(),
                            format!("{output_kind} {output_component}"),
                        ));
                    }
                    read_vec3(view(bin, json, output)?.0)
                        .into_iter()
                        .map(|value| [value[0], value[1], value[2], 0.0])
                        .collect()
                }
            };
            // One row a key (three for CUBICSPLINE's in-tangent, value and
            // out-tangent).
            let rows_a_key = match interpolation {
                Interpolation::CubicSpline => 3,
                Interpolation::Linear | Interpolation::Step => 1,
            };
            if values.len() != times.len() * rows_a_key {
                return Err(GlbError::ClipValueCount(
                    animation,
                    channel,
                    values.len(),
                    times.len(),
                ));
            }
            channels.push(Channel {
                target: target_key,
                path,
                interpolation,
                times,
                values,
                width,
            });
        }
        clips.push(Clip { name, channels });
    }
    Ok(clips)
}

/// How many numbers a `weights` channel's value row carries: the morph-target
/// count of mesh 0, when the node the channel names is the node that draws it.
///
/// glTF addresses a `weights` channel to a node instantiating a mesh with
/// morph targets; this renderer draws mesh 0 and weighs at most [`MAX_MORPH`]
/// targets, so a channel on any other node, on a mesh with no targets, or on
/// one past the budget is refused by name rather than sampled into a length the
/// draw cannot take.
///
/// MUT:clip-weights-target-unchecked — reading the width from the first mesh
/// whatever node the channel names reds
/// `a_weights_channel_that_does_not_fit_the_mesh_is_refused_by_name`.
fn weights_width(
    json: &Json,
    node_index: usize,
    animation: usize,
    channel: usize,
) -> Result<usize, GlbError> {
    let mesh = json
        .get("nodes")
        .and_then(|nodes| nodes.at(node_index))
        .and_then(|node| node.get("mesh"))
        .and_then(Json::as_usize);
    if mesh != Some(0) {
        return Err(GlbError::ClipWeightsNode(animation, channel, node_index));
    }
    let targets = json
        .get("meshes")
        .and_then(|meshes| meshes.at(0))
        .and_then(|mesh| mesh.get("primitives"))
        .and_then(|primitives| primitives.at(0))
        .and_then(|primitive| primitive.get("targets"))
        .and_then(|targets| match targets {
            Json::Array(items) => Some(items.len()),
            _ => None,
        })
        .unwrap_or(0);
    if !(1..=MAX_MORPH).contains(&targets) {
        return Err(GlbError::ClipWeightsTargets(animation, channel, targets));
    }
    Ok(targets)
}

/// The key count an accessor declares, so a truncated buffer is refused
/// rather than read as a shorter clip.
fn accessor_count(json: &Json, accessor_index: usize) -> usize {
    json.get("accessors")
        .and_then(|accessors| accessors.at(accessor_index))
        .and_then(|accessor| accessor.get("count"))
        .and_then(Json::as_usize)
        .unwrap_or(0)
}

/// A node's `[f32; N]` field, with the specification's default for a component
/// it leaves out. A field that is not a list at all (a node's `matrix` checked
/// above) reads as the default too: there is nothing to override in it.
fn f32_list<const N: usize>(node: &Json, key: &str, default: [f32; N]) -> [f32; N] {
    let mut out = default;
    if let Some(value) = node.get(key) {
        for (slot, cell) in out.iter_mut().enumerate() {
            if let Some(Json::Number(number)) = value.at(slot) {
                *cell = *number as f32;
            }
        }
    }
    out
}

fn mat4_of(values: &[Json]) -> Mat4 {
    let mut out = [[0.0f32; 4]; 4];
    for (index, column) in out.iter_mut().enumerate() {
        for (row, cell) in column.iter_mut().enumerate() {
            if let Some(Json::Number(number)) = values.get(index * 4 + row) {
                *cell = *number as f32;
            }
        }
    }
    Mat4(out)
}

/// The primitive's morph targets, each checked against the mesh: no more than
/// `MAX_MORPH`, and every per-vertex array as long as the position array.
fn read_targets(
    json: &Json,
    bin: &[u8],
    prim: &Json,
    vertices: usize,
) -> Result<Vec<MorphTarget>, GlbError> {
    let Some(targets) = prim.get("targets").and_then(|t| match t {
        Json::Array(items) => Some(items),
        _ => None,
    }) else {
        return Ok(Vec::new());
    };
    if targets.len() > MAX_MORPH {
        return Err(GlbError::TooManyMorphTargets(0, targets.len()));
    }
    let names = target_names(json, prim);
    let mut out = Vec::with_capacity(targets.len());
    for (slot, target) in targets.iter().enumerate() {
        let positions = match target.get("POSITION").and_then(Json::as_usize) {
            Some(accessor) => read_vec3(view(bin, json, accessor)?.0),
            // A target with no POSITION moves nothing: glTF lets a target
            // carry only a normal delta, and a zero delta is what that is.
            None => vec![[0.0; 3]; vertices],
        };
        // A shorter buffer would make the GPU skip the draw (an enabled
        // attribute array with too few vertices is a WebGL INVALID_OPERATION)
        // and nothing in this crate would ever know; name it here instead.
        if positions.len() != vertices {
            return Err(GlbError::MorphVertexCount(slot, positions.len(), vertices));
        }
        let normals = match target.get("NORMAL").and_then(Json::as_usize) {
            Some(accessor) => read_vec3(view(bin, json, accessor)?.0),
            None => Vec::new(),
        };
        if !normals.is_empty() && normals.len() != vertices {
            return Err(GlbError::MorphVertexCount(slot, normals.len(), vertices));
        }
        out.push(MorphTarget {
            name: names.get(slot).cloned(),
            positions,
            normals,
        });
    }
    Ok(out)
}

/// The targets' names: `mesh.extras.targetNames`, or the primitive's own
/// `extras.targetNames` when the mesh carries none (a fallback beyond the
/// specification, which names it on the mesh; kept because the lookup is
/// otherwise identical). A slot the file does not name has no entry, so a
/// document drives it by `index`.
///
/// The specification says the list and the primitive's `targets` have the same
/// length, so a shorter or longer list is a file this reader cannot trust; it
/// is taken as a PREFIX when short (the names it does give are the ones at
/// those slots — no name slides) and truncated when long. Neither shape can
/// mis-address a slot, which is why it is a tolerance and not a refusal.
///
/// A list holding anything that is not a string is discarded WHOLE rather
/// than compacted: dropping a `null` entry would slide every later name down a
/// slot and silently point a document at the wrong vertices. (three.js does
/// not discard it — it only warns when the list's LENGTH differs from the
/// target count, and otherwise indexes its dictionary by whatever the entry
/// is — so this is deliberately stricter, not a copy.) An unusable list leaves
/// every slot unnamed, which is the honest reading: addresses by `#index`
/// still work.
fn target_names(json: &Json, prim: &Json) -> Vec<String> {
    fn strings(of: &Json) -> Option<Vec<String>> {
        let Json::Array(items) = of.get("extras")?.get("targetNames")? else {
            return None;
        };
        let mut names = Vec::with_capacity(items.len());
        for item in items {
            let Json::String(name) = item else {
                return None;
            };
            names.push(name.clone());
        }
        Some(names)
    }
    json.get("meshes")
        .and_then(|m| m.at(0))
        .and_then(strings)
        .or_else(|| strings(prim))
        .unwrap_or_default()
}

fn read_vec3(bytes: &[u8]) -> Vec<[f32; 3]> {
    let (chunks, _rest) = bytes.as_chunks::<12>();
    chunks
        .iter()
        .map(|c| {
            let f = |i: usize| f32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
            [f(0), f(4), f(8)]
        })
        .collect()
}

fn read_u16(bytes: &[u8]) -> Vec<u32> {
    let (chunks, _rest) = bytes.as_chunks::<2>();
    chunks
        .iter()
        .map(|c| u16::from_le_bytes(*c) as u32)
        .collect()
}

fn read_vec2(bytes: &[u8]) -> Vec<[f32; 2]> {
    let (chunks, _rest) = bytes.as_chunks::<8>();
    chunks
        .iter()
        .map(|c| {
            let f = |i: usize| f32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
            [f(0), f(4)]
        })
        .collect()
}

fn read_u32(bytes: &[u8]) -> Vec<u32> {
    let (chunks, _rest) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| u32::from_le_bytes(*c)).collect()
}

fn read_f32(bytes: &[u8]) -> Vec<f32> {
    let (chunks, _rest) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// `JOINTS_0` as four bytes a vertex: the form Blender and the corpus's
/// Soldier write, and the one a u16 reader would halve into two vertices.
fn read_u8x4(bytes: &[u8]) -> Vec<[u16; 4]> {
    let (chunks, _rest) = bytes.as_chunks::<4>();
    chunks
        .iter()
        .map(|c| {
            [
                u16::from(c[0]),
                u16::from(c[1]),
                u16::from(c[2]),
                u16::from(c[3]),
            ]
        })
        .collect()
}

fn read_u16x4(bytes: &[u8]) -> Vec<[u16; 4]> {
    let (chunks, _rest) = bytes.as_chunks::<8>();
    chunks
        .iter()
        .map(|c| {
            [
                u16::from_le_bytes([c[0], c[1]]),
                u16::from_le_bytes([c[2], c[3]]),
                u16::from_le_bytes([c[4], c[5]]),
                u16::from_le_bytes([c[6], c[7]]),
            ]
        })
        .collect()
}

fn read_f32x4(bytes: &[u8]) -> Vec<[f32; 4]> {
    let (chunks, _rest) = bytes.as_chunks::<16>();
    chunks
        .iter()
        .map(|c| {
            let f = |i: usize| f32::from_le_bytes([c[i], c[i + 1], c[i + 2], c[i + 3]]);
            [f(0), f(4), f(8), f(12)]
        })
        .collect()
}

/// The inverse bind matrices, column-major as GL and this crate's `Mat4` both
/// want them (glTF stores a matrix the same way round).
fn read_mat4(bytes: &[u8]) -> Vec<Mat4> {
    let (chunks, _rest) = bytes.as_chunks::<64>();
    chunks
        .iter()
        .map(|c| {
            let mut columns = [[0.0f32; 4]; 4];
            for (index, column) in columns.iter_mut().enumerate() {
                for (row, cell) in column.iter_mut().enumerate() {
                    let at = index * 16 + row * 4;
                    *cell = f32::from_le_bytes([c[at], c[at + 1], c[at + 2], c[at + 3]]);
                }
            }
            Mat4(columns)
        })
        .collect()
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;

    #[test]
    fn parses_the_repository_s_own_cube() {
        // The file the component is built with (`boot.rs` includes the same
        // one); the first cut pinned the repository's `assets/` copy, so the
        // test could stay green while the component shipped a different file.
        let bytes = include_bytes!("../scenes/cube.glb");
        let mesh = read_mesh(bytes).unwrap();
        assert_eq!(mesh.positions.len(), 24);
        assert_eq!(mesh.normals.len(), 24);
        assert_eq!(mesh.indices.len(), 36);
        // A unit cube of edge 1: every coordinate is -0.5 or 0.5.
        assert!(
            mesh.positions.iter().flatten().all(|v| v.abs() == 0.5),
            "{:?}",
            &mesh.positions[..2]
        );
        assert!(mesh.indices.iter().all(|&i| i < 24));
        // And no morph targets: the plain cube has no `targets`, which is an
        // empty list and not four zero deltas.
        assert!(mesh.morph_targets.is_empty());
    }

    /// Wrap a JSON chunk and a BIN chunk in the glb container.
    fn glb(json: &str, bin: &[u8]) -> Vec<u8> {
        let mut document = json.as_bytes().to_vec();
        while !document.len().is_multiple_of(4) {
            document.push(b' ');
        }
        let total = 12 + 8 + document.len() + 8 + bin.len();
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(document.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&document);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(bin);
        out
    }

    /// Blank a stretch of the JSON chunk with spaces, keeping every byte
    /// count the header states. (The BIN chunk is not UTF-8, so the glb is
    /// edited as bytes, not as text.)
    fn blank(bytes: &[u8], what: &str) -> Vec<u8> {
        let at = bytes
            .windows(what.len())
            .position(|w| w == what.as_bytes())
            .unwrap_or_else(|| panic!("{what:?} is in the glb"));
        let mut out = bytes.to_vec();
        out[at..at + what.len()].fill(b' ');
        out
    }

    /// What a hand-built glb carries: eight vertices in a triangle soup, and
    /// the morph targets described here. The repository's own fixture has two
    /// named targets and nothing else, so the refusals and the shapes it does
    /// not have are built by hand around it.
    #[derive(Default)]
    struct Spec {
        targets: usize,
        /// Where the names ride: the mesh's `extras` or the primitive's.
        names: Option<(&'static str, Vec<&'static str>)>,
        /// A name list written verbatim, for the shapes `names` cannot spell
        /// (a non-string entry, say). Wins over `names` when set.
        raw_names: Option<(&'static str, &'static str)>,
        /// The primitive's own name list, written verbatim, for the test that
        /// both places carry one.
        raw_prim_names: Option<&'static str>,
        /// Whether each target also carries a NORMAL delta.
        normals: bool,
        /// A slot whose POSITION delta has three vertices, not eight.
        short: Option<usize>,
    }

    fn f32_bytes(v: &[[f32; 3]]) -> Vec<u8> {
        v.iter().flatten().flat_map(|f| f.to_le_bytes()).collect()
    }

    fn accessor(view: usize, count: usize, kind: &str, component: u32) -> String {
        format!(
            r#"{{"bufferView":{view},"componentType":{component},"count":{count},"type":"{kind}"}}"#
        )
    }

    /// One glb to `spec`: one bufferView per accessor, one accessor per array.
    fn glb_of(spec: &Spec) -> Vec<u8> {
        let corners: [[f32; 3]; 8] = [
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        let normals = [[0.0, 1.0, 0.0]; 8];
        let indices: Vec<u16> = (0..36).map(|i| (i % 8) as u16).collect();
        let mut bin = Vec::new();
        let mut views: Vec<(usize, usize)> = Vec::new();
        fn push(bin: &mut Vec<u8>, views: &mut Vec<(usize, usize)>, bytes: &[u8]) -> usize {
            let at = bin.len();
            bin.extend_from_slice(bytes);
            views.push((at, bytes.len()));
            views.len() - 1
        }
        let p = push(&mut bin, &mut views, &f32_bytes(&corners));
        let n = push(&mut bin, &mut views, &f32_bytes(&normals));
        let i = push(
            &mut bin,
            &mut views,
            &indices
                .iter()
                .flat_map(|u| u.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let mut accessors = vec![
            accessor(p, 8, "VEC3", 5126),
            accessor(n, 8, "VEC3", 5126),
            accessor(i, 36, "SCALAR", 5123),
        ];
        let mut targets = Vec::new();
        for slot in 0..spec.targets {
            let count = if spec.short == Some(slot) { 3 } else { 8 };
            let deltas: Vec<[f32; 3]> = (0..count).map(|v| [0.0, corners[v][1], 0.0]).collect();
            let pos = push(&mut bin, &mut views, &f32_bytes(&deltas));
            let pos_index = accessors.len();
            accessors.push(accessor(pos, count, "VEC3", 5126));
            let mut target = format!(r#"{{"POSITION":{pos_index}}}"#);
            if spec.normals {
                let nd = [[0.0, 0.0, 1.0]; 8];
                let nv = push(&mut bin, &mut views, &f32_bytes(&nd));
                let ni = accessors.len();
                accessors.push(accessor(nv, 8, "VEC3", 5126));
                target = format!(r#"{{"POSITION":{pos_index},"NORMAL":{ni}}}"#);
            }
            targets.push(target);
        }
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        // A list written verbatim wins over the spelled-out one: it is how a
        // shape `names` cannot express (a non-string entry) reaches the reader.
        let written = spec.raw_names.map(|(_, raw)| raw.to_string());
        let names = match (&spec.names, &written) {
            (_, Some(raw)) => format!(r#""extras":{{"targetNames":{raw}}},"#),
            (Some((_, names)), None) => format!(
                r#""extras":{{"targetNames":[{}]}},"#,
                names
                    .iter()
                    .map(|n| format!("\"{n}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            (None, None) => String::new(),
        };
        let rides_on = spec
            .raw_names
            .map(|(where_, _)| where_)
            .or(spec.names.as_ref().map(|(where_, _)| *where_));
        let on_mesh = if rides_on == Some("mesh") {
            names.as_str()
        } else {
            ""
        };
        let written_prim = spec
            .raw_prim_names
            .map(|raw| format!(r#""extras":{{"targetNames":{raw}}},"#));
        let on_primitive = if let Some(prim) = &written_prim {
            prim.as_str()
        } else if rides_on == Some("primitive") {
            names.as_str()
        } else {
            ""
        };
        let views_json = views
            .iter()
            .map(|(offset, length)| {
                format!(r#"{{"buffer":0,"byteOffset":{offset},"byteLength":{length}}}"#)
            })
            .collect::<Vec<_>>()
            .join(",");
        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],"#,
                r#""meshes":[{{"name":"spec",{on_mesh}"primitives":[{{{on_primitive}"#,
                r#""attributes":{{"POSITION":{p},"NORMAL":{n}}},"indices":{i},"targets":[{targets}]}}]}}],"#,
                r#""accessors":[{accessors}],"bufferViews":[{views_json}],"buffers":[{{"byteLength":{length}}}]"#,
                r#"}}"#
            ),
            p = p,
            n = n,
            i = i,
            on_mesh = on_mesh,
            on_primitive = on_primitive,
            targets = targets.join(","),
            accessors = accessors.join(","),
            views_json = views_json,
            length = bin.len(),
        );
        glb(&json, &bin)
    }

    // The repository's morph fixture (`tools/make_glb.py morph`): a unit cube
    // with two targets, `tall` on slot 0 and `wide` on slot 1, each target's
    // POSITION delta being the vertex's own extent on its axis — which is what
    // makes a weight of 1 twice the height. The native still pins the picture;
    // this pins what the reader hands the GPU.
    //
    // MUT:gltf-drops-target-names — `target_names` answering an empty list
    // reds the names assertion.
    #[test]
    fn the_repository_s_morph_glb_reads_two_named_targets() {
        let bytes = include_bytes!("../../../scenes/anim/morph.glb");
        let mesh = read_mesh(bytes).unwrap();
        assert_eq!(mesh.positions.len(), 8, "eight corners");
        assert_eq!(mesh.morph_targets.len(), 2, "tall and wide");
        let names: Vec<&str> = mesh
            .morph_targets
            .iter()
            .map(|t| t.name.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(names, ["tall", "wide"], "slot 0 is tall, slot 1 is wide");
        for (delta, vertex) in mesh.morph_targets[0].positions.iter().zip(&mesh.positions) {
            assert!(
                (delta[1] - vertex[1]).abs() < 1e-9 && delta[0] == 0.0 && delta[2] == 0.0,
                "tall moves y by the vertex's own height: {delta:?} against {vertex:?}"
            );
        }
        for (delta, vertex) in mesh.morph_targets[1].positions.iter().zip(&mesh.positions) {
            assert!(
                (delta[0] - vertex[0]).abs() < 1e-9 && delta[1] == 0.0 && delta[2] == 0.0,
                "wide moves x by the vertex's own width: {delta:?} against {vertex:?}"
            );
        }
        assert!(
            mesh.morph_targets.iter().all(|t| t.normals.is_empty()),
            "the fixture carries no NORMAL deltas"
        );
    }

    // A name list holding something that is not a string is discarded WHOLE:
    // compacting it would slide every later name down a slot and point a
    // document at the wrong vertices. `targetNames: ["tall", null, "wide"]`
    // therefore names NOTHING, and `#0`/`#1` still address the targets.
    // MUT:names-compacted — a `filter_map` that drops the bad entry reds this
    // (the names come back `["tall", "wide"]` instead of none at all).
    #[test]
    fn a_target_names_list_with_a_non_string_names_nothing() {
        let reader = |raw: &'static str| {
            let spec = Spec {
                targets: 2,
                raw_names: Some(("mesh", raw)),
                ..Spec::default()
            };
            let mesh = read_mesh(&glb_of(&spec)).unwrap();
            assert_eq!(mesh.morph_targets.len(), 2);
            mesh.morph_targets
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            reader(r#"["tall", null, "wide"]"#),
            vec![None, None],
            "one bad entry discards the whole list, it does not shift the rest"
        );
        // The discriminating input: a list the same LENGTH as the target list
        // with a bad entry in it. A `filter_map` that compacted would answer
        // ["wide", None] here — the name sliding down a slot — while a
        // length-only rule would keep both names; only "whole or nothing"
        // answers [None, None].
        assert_eq!(
            reader(r#"[null, "wide"]"#),
            vec![None, None],
            "a same-length list with a bad entry is discarded whole"
        );
        // And a list that is merely SHORT is read as a prefix: the names it
        // gives sit on the slots they were written for, so nothing can slide.
        assert_eq!(
            reader(r#"["tall"]"#),
            vec![Some("tall".to_string()), None],
            "a short list names the slots it covers and leaves the rest unnamed"
        );
        assert_eq!(
            reader(r#"["tall", "wide"]"#),
            vec![Some("tall".to_string()), Some("wide".to_string())],
            "and a clean list is still read"
        );
    }
    // The mesh's `extras.targetNames` wins when both places carry one: the
    // specification puts the list on the mesh, and the primitive is only a
    // fallback for a file that has none.
    // MUT:primitive-beats-mesh — flipping the order reds this.
    #[test]
    fn the_mesh_s_name_list_wins_over_the_primitive_s() {
        let reader = |raw: &'static str, prim: &'static str| {
            let spec = Spec {
                targets: 2,
                raw_names: Some(("mesh", raw)),
                raw_prim_names: Some(prim),
                ..Spec::default()
            };
            let mesh = read_mesh(&glb_of(&spec)).unwrap();
            mesh.morph_targets
                .iter()
                .map(|t| t.name.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            reader(r#"["tall", "wide"]"#, r#"["a", "b"]"#),
            vec![Some("tall".to_string()), Some("wide".to_string())],
            "the mesh's list is the one read"
        );
    }

    // The index list of `scenes/anim/morph.glb` is u32 (`componentType` 5125),
    // and the reader has to decode it as four-byte integers: reading the same
    // bytes two at a time gives twice as many values, every one of them
    // wrong. The fixture's indices are 0..=7 over twelve triangles.
    // MUT:u32-index-read-as-u16 — `read_u16` in the 5125 arm reds this.
    #[test]
    fn a_u32_index_list_is_decoded_four_bytes_at_a_time() {
        let bytes = include_bytes!("../../../scenes/anim/morph.glb");
        let mesh = read_mesh(bytes).unwrap();
        assert_eq!(mesh.indices.len(), 36, "twelve triangles");
        assert_eq!(*mesh.indices.iter().max().unwrap(), 7, "eight corners");
        assert_eq!(
            &mesh.indices[..6],
            &[0, 1, 2, 0, 2, 3],
            "the first two triangles"
        );
    }

    // The names ride on the mesh's `extras` in the fixture; some exporters put
    // them on the primitive instead, and a reader that looked only in one
    // place would draw a named document as if its targets were unnamed.
    //
    // MUT:gltf-mesh-level-names-only — `target_names` without the primitive
    // fallback reds this.
    #[test]
    fn target_names_are_read_from_the_primitive_when_the_mesh_has_none() {
        let spec = Spec {
            targets: 2,
            names: Some(("primitive", vec!["tall", "wide"])),
            ..Spec::default()
        };
        let mesh = read_mesh(&glb_of(&spec)).unwrap();
        let names: Vec<&str> = mesh
            .morph_targets
            .iter()
            .map(|t| t.name.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(names, ["tall", "wide"]);
        // And on the mesh, the same two names read the same.
        let spec = Spec {
            targets: 2,
            names: Some(("mesh", vec!["tall", "wide"])),
            ..Spec::default()
        };
        let mesh = read_mesh(&glb_of(&spec)).unwrap();
        assert_eq!(mesh.morph_targets[1].name.as_deref(), Some("wide"));
    }

    // A file that names none of its targets still has them: the count is the
    // count, the names are `None`, and a document drives them by `index`.
    #[test]
    fn a_file_with_unnamed_targets_keeps_the_count_and_no_names() {
        let spec = Spec {
            targets: 2,
            ..Spec::default()
        };
        let mesh = read_mesh(&glb_of(&spec)).unwrap();
        assert_eq!(mesh.morph_targets.len(), 2);
        assert!(mesh.morph_targets.iter().all(|t| t.name.is_none()));
        // No `targets` key at all, and an empty one, are both zero targets.
        assert!(
            read_mesh(&blank(&glb_of(&Spec::default()), r#","targets":[]"#))
                .unwrap()
                .morph_targets
                .is_empty()
        );
        assert!(
            read_mesh(&glb_of(&Spec::default()))
                .unwrap()
                .morph_targets
                .is_empty()
        );
    }

    // Four targets are the budget (`MAX_MORPH`); five are refused by name,
    // with the mesh and the count in the message. A reader that carried them
    // all would upload five buffers and bind four: the fifth would move
    // nothing, silently.
    //
    // MUT:max-morph-unchecked — dropping the `targets.len() > MAX_MORPH` test
    // reds the first assertion.
    #[test]
    fn more_than_four_targets_are_refused_by_name() {
        let five = Spec {
            targets: 5,
            ..Spec::default()
        };
        let err = read_mesh(&glb_of(&five)).unwrap_err();
        assert_eq!(err, GlbError::TooManyMorphTargets(0, 5));
        assert_eq!(
            err.to_string(),
            format!("mesh 0 has 5 morph targets; this reader draws at most {MAX_MORPH}"),
            "the message says the number the constant holds"
        );
        // And four are read: the limit is beyond, not at.
        let four = Spec {
            targets: MAX_MORPH,
            ..Spec::default()
        };
        assert_eq!(
            read_mesh(&glb_of(&four)).unwrap().morph_targets.len(),
            MAX_MORPH
        );
    }

    // A target's NORMAL delta is read and kept, and not applied by this slice
    // (the shader keeps the base normal — the module docs say so). A reader
    // that skipped the accessor would leave the next slice re-reading the file.
    #[test]
    fn a_target_s_normal_delta_is_read_and_kept() {
        let spec = Spec {
            targets: 2,
            normals: true,
            ..Spec::default()
        };
        let mesh = read_mesh(&glb_of(&spec)).unwrap();
        for target in &mesh.morph_targets {
            assert_eq!(target.normals.len(), 8, "one normal delta per vertex");
            assert!(target.normals.iter().all(|n| n == &[0.0, 0.0, 1.0]));
        }
        // Without the key, the list is empty rather than zeros: a later slice
        // can tell "no delta" from "a zero delta".
        let plain = glb_of(&Spec {
            targets: 1,
            ..Spec::default()
        });
        assert!(
            read_mesh(&plain).unwrap().morph_targets[0]
                .normals
                .is_empty()
        );
    }

    // A target with fewer vertices than the mesh would make the GPU skip the
    // whole draw with nothing logged on this side; the reader names it.
    //
    // MUT:gltf-target-count-unchecked — dropping the length check reds this.
    #[test]
    fn a_target_with_fewer_vertices_than_the_mesh_is_refused() {
        let spec = Spec {
            targets: 2,
            short: Some(1),
            ..Spec::default()
        };
        assert_eq!(
            read_mesh(&glb_of(&spec)).unwrap_err(),
            GlbError::MorphVertexCount(1, 3, 8)
        );
    }

    // A target that carries no POSITION moves nothing: glTF lets a target be
    // only a normal delta, and the delta is read as zero rather than refused.
    #[test]
    fn a_target_with_no_position_moves_nothing() {
        let bytes = glb_of(&Spec {
            targets: 1,
            ..Spec::default()
        });
        // The one target's POSITION accessor is index 3; the primitive's own
        // POSITION (index 0) does not match. An object of spaces is empty.
        let mesh = read_mesh(&blank(&bytes, r#""POSITION":3"#)).unwrap();
        assert_eq!(mesh.morph_targets[0].positions, vec![[0.0; 3]; 8]);
    }

    #[test]
    fn refuses_a_non_glb_by_magic() {
        assert_eq!(
            read_mesh(b"not a glb at all........"),
            Err(GlbError::Magic(*b"not "))
        );
    }

    #[test]
    fn json_parses_the_shapes_a_glb_uses() {
        let v = parse_json(r#"{"a": 1, "b": [true, null, "x"], "c": {"d": -2.5e1}}"#).unwrap();
        assert_eq!(v.get("a").and_then(Json::as_usize), Some(1));
        assert_eq!(
            v.get("c").and_then(|c| c.get("d")),
            Some(&Json::Number(-25.0))
        );
    }

    // ----------------------------------------------------------------
    // The skin half
    // ----------------------------------------------------------------

    /// The fixture the web component ships: two joints in a chain, a quad, and
    /// a vertex that is half on each joint.
    fn skin_fixture() -> Model {
        read_glb(include_bytes!("../scenes/skin.glb")).unwrap()
    }

    fn identity() -> Mat4 {
        Mat4::IDENTITY
    }

    // The repository's skin fixture, read by the real reader: every number
    // checked against the file tools/make_glb.py skin writes. The inverse bind
    // matrices are NOT the identity — that is what makes a wrong global
    // transform visible in a bind pose — and the second vertex is half on each
    // joint, which is what makes a one-slot shader draw a different quad.
    //
    // MUT:gltf-joint-view-read-as-u16 — reading the u8 JOINTS_0 two bytes an
    // index reds the slot assertion (vertex 1 would name 0x0000 and 0x0100).
    #[test]
    fn the_skin_fixture_reads_two_joints_and_four_weights_a_vertex() {
        let model = skin_fixture();
        let skin = model.skin.unwrap();
        assert_eq!(skin.joints, vec![1, 2], "the skin names nodes 1 and 2");
        assert_eq!(skin.inverse_bind_matrices.len(), 2, "one matrix a joint");
        assert_eq!(skin.inverse_bind_matrices[0].0[3], [0.0, -1.0, 0.0, 1.0]);
        assert_eq!(
            skin.inverse_bind_matrices[1].0[3],
            [-1.0, -1.0, 0.0, 1.0],
            "arm-b binds at (1,1,0), so its inverse bind moves the origin there"
        );
        assert!(
            skin.inverse_bind_matrices[0] != identity(),
            "the fixture's bind pose is not the identity: a dropped inverse bind \
             matrix has to move something"
        );
        let names: Vec<&str> = skin
            .nodes
            .iter()
            .map(|node| node.name.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(names, ["rig", "arm-a", "arm-b", "body"]);
        assert_eq!(skin.nodes[0].children, vec![1, 3], "the rig holds both");
        assert_eq!(skin.nodes[1].children, vec![2], "arm-a parents arm-b");
        assert!(skin.nodes[2].children.is_empty());
        assert_eq!(
            skin.nodes[1].local,
            Local::Trs {
                translation: [0.0, 1.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0; 3],
            },
            "a node with no rotation or scale gets the specification's defaults"
        );
        // The mesh's own half: four vertices, six indices, and the two
        // attribute arrays the shader weighs.
        assert_eq!(model.mesh.positions.len(), 4);
        assert_eq!(model.mesh.indices, vec![0, 2, 1, 1, 2, 3]);
        assert_eq!(
            model.mesh.joints,
            vec![[0, 0, 0, 0], [0, 1, 0, 0], [1, 0, 0, 0], [1, 0, 0, 0]],
            "u8 joints, four bytes a vertex"
        );
        assert_eq!(
            model.mesh.weights,
            vec![
                [1.0, 0.0, 0.0, 0.0],
                [0.5, 0.5, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0, 0.0],
            ],
            "the second vertex is half on each joint"
        );
    }

    // A file with no skin reads no joint attributes at all, and its Model says
    // so: the shader then reads the disabled attributes' constants and
    // u_joints[0] is the identity, which leaves every vertex where it was.
    #[test]
    fn a_file_with_no_skin_reads_no_joint_attributes() {
        let model = read_glb(include_bytes!("../scenes/cube.glb")).unwrap();
        assert!(model.skin.is_none(), "cube.glb carries no skins");
        assert!(model.mesh.joints.is_empty());
        assert!(model.mesh.weights.is_empty());
    }

    /// A hand-built skinned glb around a three-vertex triangle: one joint
    /// chain of \`joints\` nodes, one mesh node, and the switches the refusals
    /// need.
    struct SkinSpec {
        joints: usize,
        /// JOINTS_0's component type: 5121 (u8) or 5123 (u16).
        component: u32,
        /// A byteStride on the joint view, for the strided refusal.
        stride: Option<usize>,
        /// Whether the primitive also carries JOINTS_1.
        second_set: bool,
        /// Whether the skin writes inverseBindMatrices at all.
        inverse_bind: bool,
        /// The skin the drawing node names; None writes no skin key.
        mesh_skin: Option<usize>,
        /// Whether the primitive carries JOINTS_0 / WEIGHTS_0.
        attributes: bool,
        /// What vertex 0 names.
        vertex_joints: [u16; 4],
        /// What vertex 0 weighs (vertices 1 and 2 weigh joint 0 at 1.0).
        weights: [f32; 4],
        /// The pair the WEIGHTS_0 accessor DECLARES. The bytes stay f32: a
        /// declared pair other than (5126, "VEC4") is refused before they are
        /// read.
        weight_kind: (u32, &'static str),
        /// Put the skin's last joint past the node list.
        bad_joint: bool,
        /// Write the joint nodes without names.
        name_joints: bool,
        /// Write `skins[].joints` in reverse node order.
        joints_order_swapped: bool,
    }

    impl Default for SkinSpec {
        fn default() -> Self {
            SkinSpec {
                joints: 2,
                component: 5123,
                stride: None,
                second_set: false,
                inverse_bind: true,
                mesh_skin: Some(0),
                attributes: true,
                vertex_joints: [0, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
                weight_kind: (5126, "VEC4"),
                bad_joint: false,
                name_joints: true,
                joints_order_swapped: false,
            }
        }
    }

    fn skin_glb(spec: &SkinSpec) -> Vec<u8> {
        fn push(bin: &mut Vec<u8>, views: &mut Vec<(usize, usize)>, bytes: &[u8]) -> usize {
            let at = bin.len();
            bin.extend_from_slice(bytes);
            while !bin.len().is_multiple_of(4) {
                bin.push(0);
            }
            views.push((at, bytes.len()));
            views.len() - 1
        }
        let positions: [[f32; 3]; 3] = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        let mut bin: Vec<u8> = Vec::new();
        let mut views: Vec<(usize, usize)> = Vec::new();
        let position = push(
            &mut bin,
            &mut views,
            &positions
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let normal = push(
            &mut bin,
            &mut views,
            &[[0.0f32, 0.0, 1.0]; 3]
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        // Three vertices, four slots each: four bytes a row as u8, eight as u16.
        let rows: Vec<[u16; 4]> = vec![spec.vertex_joints, [0; 4], [0; 4]];
        let joint_bytes: Vec<u8> = if spec.component == 5121 {
            rows.iter().flatten().map(|value| *value as u8).collect()
        } else {
            rows.iter()
                .flat_map(|row| row.iter().flat_map(|value| value.to_le_bytes()))
                .collect()
        };
        let joint = push(&mut bin, &mut views, &joint_bytes);
        let weight_rows: [[f32; 4]; 3] = [spec.weights, [1.0, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0]];
        let weight = push(
            &mut bin,
            &mut views,
            &weight_rows
                .iter()
                .flatten()
                .flat_map(|f| f.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let index = push(
            &mut bin,
            &mut views,
            &[0u16, 1, 2]
                .iter()
                .flat_map(|i| i.to_le_bytes())
                .collect::<Vec<u8>>(),
        );
        let mut accessors = vec![
            accessor(position, 3, "VEC3", 5126),
            accessor(normal, 3, "VEC3", 5126),
            accessor(joint, 3, "VEC4", spec.component),
            accessor(weight, 3, spec.weight_kind.1, spec.weight_kind.0),
            accessor(index, 3, "SCALAR", 5123),
        ];
        let inverse_bind = if spec.inverse_bind {
            let mut bytes = Vec::new();
            for at in 0..spec.joints {
                let matrix = Mat4::trs([at as f32, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0], [1.0; 3]);
                for column in matrix.0 {
                    for value in column {
                        bytes.extend_from_slice(&value.to_le_bytes());
                    }
                }
            }
            let view = push(&mut bin, &mut views, &bytes);
            let slot = accessors.len();
            accessors.push(accessor(view, spec.joints, "MAT4", 5126));
            Some(slot)
        } else {
            None
        };
        let mesh_node = spec.joints + 1;
        let mut rig_children: Vec<usize> = (1..=spec.joints).collect();
        rig_children.push(mesh_node);
        let mut joint_nodes = String::new();
        for at in 1..=spec.joints {
            let named = if spec.name_joints {
                format!("\"name\":\"joint{at}\",")
            } else {
                String::new()
            };
            joint_nodes.push_str(&format!("{{{named}\"translation\":[{at},0,0]}},"));
        }
        let skin_key = match spec.mesh_skin {
            Some(index) => format!(",\"skin\":{index}"),
            None => String::new(),
        };
        let attributes = if spec.attributes {
            let extra = if spec.second_set {
                ",\"JOINTS_1\":2"
            } else {
                ""
            };
            format!(",\"JOINTS_0\":2,\"WEIGHTS_0\":3{extra}")
        } else {
            String::new()
        };
        let mut joint_list: Vec<usize> = (1..=spec.joints).collect();
        if spec.joints_order_swapped {
            joint_list.reverse();
        }
        if spec.bad_joint {
            // One past the next index: nodes are 0 .. nodes.len()-1 (rig, the
            // joints, then the mesh), so this names no node at all.
            joint_list[spec.joints - 1] = spec.joints + 2;
        }
        let inverse = match inverse_bind {
            Some(slot) => format!(",\"inverseBindMatrices\":{slot}"),
            None => String::new(),
        };
        let views_json = views
            .iter()
            .enumerate()
            .map(|(slot, (offset, length))| {
                let stride = match spec.stride {
                    Some(stride) if slot == joint => format!(",\"byteStride\":{stride}"),
                    _ => String::new(),
                };
                format!("{{\"buffer\":0,\"byteOffset\":{offset},\"byteLength\":{length}{stride}}}")
            })
            .collect::<Vec<_>>()
            .join(",");
        let json = format!(
            concat!(
                "{{\"asset\":{{\"version\":\"2.0\"}},\"scene\":0,\"scenes\":[{{\"nodes\":[0]}}],",
                "\"nodes\":[{{\"children\":{rig_children:?}}},{joint_nodes}{{\"mesh\":0{skin_key}}}],",
                "\"meshes\":[{{\"primitives\":[{{\"attributes\":{{\"POSITION\":0,\"NORMAL\":1{attributes}}},",
                "\"indices\":4}}]}}],",
                "\"skins\":[{{\"joints\":{joint_list:?}{inverse}}}],",
                "\"accessors\":[{accessors}],\"bufferViews\":[{views_json}],",
                "\"buffers\":[{{\"byteLength\":{length}}}]}}"
            ),
            rig_children = rig_children,
            joint_nodes = joint_nodes,
            skin_key = skin_key,
            attributes = attributes,
            joint_list = joint_list,
            inverse = inverse,
            accessors = accessors.join(","),
            views_json = views_json,
            length = bin.len(),
        );
        glb(&json, &bin)
    }

    // A u16 joint list is eight bytes a row where a u8 one is four: a reader
    // that took the narrow path would answer four vertices for three and put
    // the high byte in a slot of its own.
    //
    // MUT:gltf-u16-joints-read-as-u8 — reading [u8; 4] chunks reds the slot
    // assertions below.
    #[test]
    fn a_u16_joint_list_is_decoded_two_bytes_at_a_time() {
        let spec = SkinSpec {
            component: 5123,
            vertex_joints: [1, 0, 0, 0],
            ..SkinSpec::default()
        };
        let model = read_glb(&skin_glb(&spec)).unwrap();
        assert_eq!(model.mesh.joints.len(), 3, "one row a vertex");
        assert_eq!(model.mesh.joints[0], [1, 0, 0, 0], "slot 1 on vertex 0");
        // And the same file with u8 indices reads the same way.
        let spec = SkinSpec {
            component: 5121,
            vertex_joints: [1, 0, 0, 0],
            ..SkinSpec::default()
        };
        let model = read_glb(&skin_glb(&spec)).unwrap();
        assert_eq!(model.mesh.joints[0], [1, 0, 0, 0]);
        assert_eq!(model.mesh.joints.len(), 3);
    }

    // A skin with more joints than the shader's palette is refused by name,
    // with the count and the budget in the message: a 33-joint file against a
    // 32-slot array would leave the last joints stuck at the bind pose with
    // nothing said.
    //
    // MUT:max-joints-unchecked — dropping the skin.joints.len() > MAX_JOINTS
    // test reds this (the file is accepted and the palette is truncated).
    #[test]
    fn more_joints_than_the_palette_holds_are_refused_by_name() {
        let spec = SkinSpec {
            joints: MAX_JOINTS + 1,
            ..SkinSpec::default()
        };
        let error = read_glb(&skin_glb(&spec)).unwrap_err();
        assert_eq!(error, GlbError::TooManyJoints(MAX_JOINTS + 1));
        assert_eq!(
            error.to_string(),
            format!(
                "the skin has {} joints; this reader uploads at most {MAX_JOINTS}",
                MAX_JOINTS + 1
            ),
            "the message says the number the constant holds"
        );
        // And a skin of exactly MAX_JOINTS is read: the limit is beyond, not at.
        let spec = SkinSpec {
            joints: MAX_JOINTS,
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec))
                .unwrap()
                .skin
                .unwrap()
                .joints
                .len(),
            MAX_JOINTS
        );
    }

    // A vertex that names a joint the palette does not have is undefined in
    // GLSL — not clamped — so the reader refuses it by name. The index is the
    // vertex's own, and the palette's length is in the message.
    //
    // MUT:joint-index-unchecked — dropping the loop over mesh.joints reds
    // this.
    #[test]
    fn a_joint_index_past_the_palette_is_refused() {
        let spec = SkinSpec {
            vertex_joints: [0, 7, 0, 0],
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::JointIndex(0, 7, 2)
        );
    }

    // A view that steps over more bytes than one element is not this reader's
    // layout: read packed, the next vertex's bytes land in this vertex's slots.
    // Refused by name, with the accessor, the stride and the data's width in
    // the message (the corpus's Soldier writes its joint and weight arrays into
    // one 32-byte stride).
    //
    // MUT:stride-ignored — using width as the stride reds this (the file is
    // accepted and the joint rows are read from the wrong offsets).
    #[test]
    fn a_strided_view_is_refused_by_name() {
        let spec = SkinSpec {
            stride: Some(32),
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::Strided(2, 32, 8),
            "accessor 2 (JOINTS_0) steps 32 bytes for 8 bytes of data"
        );
    }

    // The two halves have to agree: a node that names a skin whose primitive
    // carries no joint attributes poses nothing, and joint attributes on a node
    // that names no skin are weights for a matrix nothing computed. A second
    // joint set is refused by name as well — the shader has one of four.
    #[test]
    fn a_skin_and_its_attributes_have_to_agree() {
        let spec = SkinSpec {
            attributes: false,
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::SkinWithoutWeights(0)
        );
        let spec = SkinSpec {
            mesh_skin: None,
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::WeightsWithoutSkin(3),
            "the error names the node that draws the mesh"
        );
        let spec = SkinSpec {
            second_set: true,
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::ExtraJointSet("JOINTS_1")
        );
    }

    // glTF normalises a vertex's four weights to sum to 1. The shader takes
    // them as written, so a vertex whose weights sum to 0.5 is drawn at half
    // the distance from the model origin with nothing said; refused by name,
    // with the vertex and the sum it gave.
    //
    // MUT:weight-sum-unchecked — dropping the sum loop reds this (the file is
    // accepted and the vertex shrinks).
    #[test]
    fn a_vertex_whose_weights_do_not_sum_to_one_is_refused() {
        let spec = SkinSpec {
            weights: [0.5, 0.0, 0.0, 0.0],
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::WeightSum(0, 0.5)
        );
        // And an exporter's rounding is not a refusal: 0.9999999 sums to 1
        // within the tolerance the reader allows.
        let spec = SkinSpec {
            weights: [0.9999, 0.0001, 0.0, 0.0],
            ..SkinSpec::default()
        };
        assert!(read_glb(&skin_glb(&spec)).is_ok());
    }

    // WEIGHTS_0 is VEC4 FLOAT. A normalised u8/u16 weight array is legal glTF
    // and not read here; without the declared-pair check its four bytes a row
    // would be taken as an f32 row and reported as a vertex-count mismatch,
    // naming the wrong problem. A MAT4 of sixteen floats shares the width of
    // four f32 rows' worth of data and must not be accepted as four vertices.
    //
    // MUT:weight-type-unchecked — dropping the declared-pair check reds both
    // assertions (the u8 array becomes a count error, the MAT4 is accepted).
    #[test]
    fn an_integer_or_matrix_weight_array_is_refused_by_name() {
        let spec = SkinSpec {
            weight_kind: (5121, "VEC4"),
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::UnsupportedAccessor(3, "WEIGHTS_0 VEC4 5121".into()),
            "a normalised u8 weight array is refused as itself, not as a count"
        );
        let spec = SkinSpec {
            weight_kind: (5126, "MAT4"),
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::UnsupportedAccessor(3, "WEIGHTS_0 MAT4 5126".into()),
            "a MAT4 is not four vertices' weights"
        );
    }

    // glTF's weights are not negative and are finite numbers. The sum check
    // alone lets a negative row whose sum happens to be 1 through ([-1, 2, 0,
    // 0] sums to 1), and lets a NaN through because every comparison with NaN
    // is false.
    //
    // MUT:weight-negative-unchecked — dropping the sign test reds the first
    // case; MUT:weight-nan-unchecked — dropping the finite test reds the
    // second.
    #[test]
    fn a_negative_or_non_finite_weight_is_refused() {
        let spec = SkinSpec {
            weights: [-1.0, 2.0, 0.0, 0.0],
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::WeightNegative(0, -1.0),
            "the negative weight is named even though the row sums to 1"
        );
        let spec = SkinSpec {
            weights: [f32::NAN, 1.0, 0.0, 0.0],
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::WeightNotFinite(0),
            "a NaN weight is refused before the sum it would poison"
        );
    }

    // A skin whose joints list names an index past the file's node list is
    // refused when the file is read, with the skin and the index in the
    // message. Left unchecked, the palette would index the node list per frame
    // and panic inside the browser.
    //
    // MUT:skin-node-unchecked — dropping the joint >= nodes.len() test reds the
    // unwrap_err() here (the mutation seat measured the whole suite staying
    // green without this test).
    #[test]
    fn a_skin_joint_past_the_node_list_is_refused() {
        let spec = SkinSpec {
            bad_joint: true,
            ..SkinSpec::default()
        };
        assert_eq!(
            read_glb(&skin_glb(&spec)).unwrap_err(),
            GlbError::SkinNode(0, 4),
            "nodes are 0..3 (rig, two joints, mesh), so joint 4 names none"
        );
        assert_eq!(
            GlbError::SkinNode(0, 4).to_string(),
            "skin 0 names node 4 and the file has no such node"
        );
    }

    // glTF lets a skin omit inverseBindMatrices; the specification says the
    // identity is assumed, so that is one identity matrix a joint rather than a
    // refusal.
    #[test]
    fn a_skin_without_inverse_bind_matrices_binds_the_identity() {
        let spec = SkinSpec {
            inverse_bind: false,
            vertex_joints: [1, 0, 0, 0],
            ..SkinSpec::default()
        };
        let skin = read_glb(&skin_glb(&spec)).unwrap().skin.unwrap();
        assert_eq!(skin.inverse_bind_matrices, vec![identity(); 2]);
    }

    // The corpus's own skinned model: its skin document is read (49 joints, a
    // 49-matrix inverse bind, a 68-node scene graph) and the mesh is refused by
    // name over the stride its joint and weight arrays are interleaved in. Both
    // halves are the real file, so the reader is measured against what an
    // exporter writes and not only against its own fixtures.
    //
    // MUT:gltf-soldier-joints — the joint list is NODE indices; a reader that
    // answered palette slot numbers (0, 1, 2, ...) reds the node assertion.
    #[test]
    fn the_corpus_s_soldier_reads_its_skin_document() {
        let bytes = include_bytes!("../../../scenes/probes/anim-clips/Soldier.glb");
        let (json, bin) = chunks(bytes).unwrap();
        let skin = read_skin(&json, bin).unwrap().unwrap();
        assert_eq!(skin.joints.len(), 49, "the soldier's skeleton");
        assert_eq!(skin.inverse_bind_matrices.len(), 49);
        assert_eq!(skin.joints[0], 3, "the hip is node 3");
        assert_eq!(skin.nodes.len(), 68, "the file's scene graph");
        assert_eq!(skin.nodes[3].name.as_deref(), Some("mixamorig:Hips"));
        // And the mesh half is refused by name: JOINTS_0 and WEIGHTS_0 share
        // one bufferView of stride 32.
        assert!(matches!(
            read_glb(bytes).unwrap_err(),
            GlbError::Strided(_, _, _)
        ));
    }

    // A node written as a matrix rather than as TRS keeps that matrix as its
    // local transform — there is no TRS to override — and a matrix that is not
    // sixteen numbers is refused by name rather than read as a short transform.
    #[test]
    fn a_node_written_as_a_matrix_keeps_it() {
        let json =
            parse_json("{\"nodes\":[{\"matrix\":[1,0,0,0,0,1,0,0,0,0,1,0,9,9,9,1]}]}").unwrap();
        let nodes = read_nodes(&json).unwrap();
        assert_eq!(
            nodes[0].local,
            Local::Matrix(Mat4([
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [9.0, 9.0, 9.0, 1.0],
            ])),
            "column-major, as glTF writes it"
        );
        assert_eq!(
            read_nodes(&parse_json("{\"nodes\":[{\"matrix\":[1,2]}]}").unwrap()).unwrap_err(),
            GlbError::NodeMatrix(0, 2)
        );
    }

    // ----------------------------------------------------------------
    // The texture half
    // ----------------------------------------------------------------

    // Two tiny baseline JPEGs, embedded as bytes rather than encoded at test
    // time: the standard library has no JPEG writer, and a test that called a
    // system encoder would depend on that encoder's bytes. Both are 4x4,
    // baseline (SOF0), 4:4:4, quality 95, generated once with Pillow 12.3.0
    // (`Image.save(..., "JPEG", quality=95, subsampling=0, progressive=False,
    // optimize=False)`) and frozen here. The colour one is also the image the
    // `texture-jpeg` fixture in `tools/make_glb.py` embeds.
    //
    // The assertions that use them read key pixels and channel relations, not
    // every byte: JPEG is lossy, so only the direction and rough magnitude of a
    // channel survive the decoder.
    const JPEG_4X4: &[u8] = &[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x02, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x02, 0x01, 0x01, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x04, 0x03, 0x02, 0x02, 0x02,
        0x02, 0x05, 0x04, 0x04, 0x03, 0x04, 0x06, 0x05, 0x06, 0x06, 0x06, 0x05, 0x06, 0x06, 0x06,
        0x07, 0x09, 0x08, 0x06, 0x07, 0x09, 0x07, 0x06, 0x06, 0x08, 0x0b, 0x08, 0x09, 0x0a, 0x0a,
        0x0a, 0x0a, 0x0a, 0x06, 0x08, 0x0b, 0x0c, 0x0b, 0x0a, 0x0c, 0x09, 0x0a, 0x0a, 0x0a, 0xff,
        0xdb, 0x00, 0x43, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x02, 0x05, 0x03, 0x03, 0x05, 0x0a,
        0x07, 0x06, 0x07, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a,
        0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a,
        0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a,
        0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0x0a, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x00, 0x04,
        0x00, 0x04, 0x03, 0x01, 0x11, 0x00, 0x02, 0x11, 0x01, 0x03, 0x11, 0x01, 0xff, 0xc4, 0x00,
        0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
        0xff, 0xc4, 0x00, 0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
        0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a,
        0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
        0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6,
        0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7,
        0xf8, 0xf9, 0xfa, 0xff, 0xc4, 0x00, 0x1f, 0x01, 0x00, 0x03, 0x01, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05,
        0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0xff, 0xc4, 0x00, 0xb5, 0x11, 0x00, 0x02, 0x01, 0x02,
        0x04, 0x04, 0x03, 0x04, 0x07, 0x05, 0x04, 0x04, 0x00, 0x01, 0x02, 0x77, 0x00, 0x01, 0x02,
        0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22,
        0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15,
        0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
        0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47,
        0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66,
        0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84,
        0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a,
        0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7,
        0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4,
        0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea,
        0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00, 0x0c, 0x03, 0x01,
        0x00, 0x02, 0x11, 0x03, 0x11, 0x00, 0x3f, 0x00, 0xfc, 0xa2, 0xf8, 0xf3, 0xff, 0x00, 0x25,
        0x5f, 0x55, 0xff, 0x00, 0xb6, 0x1f, 0xfa, 0x22, 0x3a, 0xff, 0x00, 0x54, 0xbe, 0x84, 0xbf,
        0xf2, 0x8c, 0x59, 0x07, 0xfd, 0xcd, 0x7f, 0xea, 0x6e, 0x24, 0xfd, 0x03, 0xe9, 0x7d, 0xff,
        0x00, 0x29, 0x13, 0x9d, 0xff, 0x00, 0xdc, 0xb7, 0xfe, 0xa2, 0x61, 0xcf, 0xff, 0xd9,
    ];

    // A greyscale 4x4 JPEG: luma 0, 40, 80, 120 across the first row and +10 a
    // row below, so every channel of a decoded texel is the same grey and the
    // alpha is 255 — the luma-to-RGB repetition this reader relies on.
    const JPEG_GREY_4X4: &[u8] = &[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x02, 0x01, 0x01, 0x01, 0x01,
        0x01, 0x02, 0x01, 0x01, 0x01, 0x02, 0x02, 0x02, 0x02, 0x02, 0x04, 0x03, 0x02, 0x02, 0x02,
        0x02, 0x05, 0x04, 0x04, 0x03, 0x04, 0x06, 0x05, 0x06, 0x06, 0x06, 0x05, 0x06, 0x06, 0x06,
        0x07, 0x09, 0x08, 0x06, 0x07, 0x09, 0x07, 0x06, 0x06, 0x08, 0x0b, 0x08, 0x09, 0x0a, 0x0a,
        0x0a, 0x0a, 0x0a, 0x06, 0x08, 0x0b, 0x0c, 0x0b, 0x0a, 0x0c, 0x09, 0x0a, 0x0a, 0x0a, 0xff,
        0xc0, 0x00, 0x0b, 0x08, 0x00, 0x04, 0x00, 0x04, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00,
        0x1f, 0x00, 0x00, 0x01, 0x05, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
        0xff, 0xc4, 0x00, 0xb5, 0x10, 0x00, 0x02, 0x01, 0x03, 0x03, 0x02, 0x04, 0x03, 0x05, 0x05,
        0x04, 0x04, 0x00, 0x00, 0x01, 0x7d, 0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21,
        0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08,
        0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a,
        0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37,
        0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53, 0x54, 0x55, 0x56,
        0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75,
        0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93,
        0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9,
        0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6,
        0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
        0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7,
        0xf8, 0xf9, 0xfa, 0xff, 0xda, 0x00, 0x08, 0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0xe0, 0x7f,
        0xe0, 0x9b, 0x7f, 0x0d, 0xbc, 0x25, 0xff, 0x00, 0x0c, 0x99, 0xe1, 0xff, 0x00, 0xf8, 0x97,
        0xfa, 0xf7, 0x1f, 0xdc, 0x4f, 0x6a, 0xff, 0xd9,
    ];

    // Three tiny WebPs, frozen as bytes for the reason the JPEGs above are:
    // the standard library has no WebP writer, and a test that called a system
    // encoder would depend on that encoder's bytes. All three are lossless
    // (VP8L), generated once with Pillow 12.3.0 (`Image.save(buf, "WEBP",
    // lossless=True, exact=True, quality=100, method=0)`, libwebp's lossless
    // encoder) and frozen here. The 4x4 one is also the image the `webp`
    // fixture in `tools/make_glb.py` embeds.
    //
    // Lossless is what makes an exact texel assertion possible: every channel
    // of every texel is the one that was written, alpha included — the opposite
    // of the JPEG constants above, where only a trend survives.
    //
    // `WEBP_4X4` is four 2x2-texel quadrant cells, red top-left, green
    // top-right, blue bottom-left, white bottom-right, and carries NO alpha
    // channel (`alpha_is_used` 0), so the decoder hands RGB8 and this reader
    // widens it to opaque.
    const WEBP_4X4: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x2c, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x4c, 0x1f, 0x00, 0x00, 0x00, 0x2f, 0x03, 0xc0, 0x00, 0x00, 0x1f, 0x20, 0x10, 0x48, 0xde,
        0x1f, 0x3a, 0x8d, 0xf9, 0x17, 0x10, 0x14, 0xfc, 0x1f, 0xdd, 0xfc, 0x47, 0x64, 0x0f, 0xe0,
        0x5a, 0xf0, 0x11, 0xfd, 0x0f, 0x06, 0x00,
    ];

    // `WEBP_2X2_ALPHA` is 2x2 — red, green, blue and a white at alpha 128 —
    // and DOES carry an alpha channel, so the decoder hands RGBA8 and the
    // reader must not widen (or flatten) it.
    const WEBP_2X2_ALPHA: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x2e, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x4c, 0x21, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x40, 0x00, 0x10, 0x1f, 0xb0, 0xff, 0x02, 0x82,
        0x82, 0xff, 0xa3, 0x13, 0x10, 0x14, 0xf9, 0x3f, 0x9a, 0x80, 0xa0, 0xe8, 0x39, 0xd3, 0xa3,
        0xb7, 0x16, 0xc0, 0x2e, 0x44, 0xf4, 0x3f, 0x02, 0x00,
    ];

    // `WEBP_ANIMATED` is an extended (`VP8X`) WebP of two 2x2 lossless frames,
    // 100 ms each, generated once with Pillow 12.3.0 (`save_all=True`,
    // `append_images=[second]`, `duration=100`, `loop=0`, `lossless=True`). A
    // glTF image is one still picture, so this file is refused by name rather
    // than decoded as its first frame; nothing else in the suite has an
    // animation.
    const WEBP_ANIMATED: &[u8] = &[
        0x52, 0x49, 0x46, 0x46, 0x84, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50, 0x56, 0x50, 0x38,
        0x58, 0x0a, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00,
        0x41, 0x4e, 0x49, 0x4d, 0x06, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x41,
        0x4e, 0x4d, 0x46, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x64, 0x00, 0x00, 0x02, 0x56, 0x50, 0x38, 0x4c, 0x0f, 0x00, 0x00,
        0x00, 0x2f, 0x01, 0x40, 0x00, 0x00, 0x07, 0x10, 0xfd, 0x8f, 0xfe, 0x07, 0x22, 0xa2, 0xff,
        0x01, 0x00, 0x41, 0x4e, 0x4d, 0x46, 0x28, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x00, 0x64, 0x00, 0x00, 0x00, 0x56, 0x50, 0x38, 0x4c,
        0x0f, 0x00, 0x00, 0x00, 0x2f, 0x01, 0x40, 0x00, 0x00, 0x07, 0x10, 0xd1, 0xff, 0xfe, 0x07,
        0x22, 0xa2, 0xff, 0x01, 0x00,
    ];

    /// A PNG of eight-bit RGBA texels, filter 0 on every row and a stored
    /// (uncompressed) DEFLATE stream, so its bytes depend on nothing but the
    /// texels. Chunk CRCs and the zlib Adler-32 are zero: minipng checks
    /// neither (its adler feature is off), and a refusal test wants a PNG that
    /// differs in exactly one thing.
    fn png_of(
        width: u32,
        height: u32,
        interlace: u8,
        texel: impl Fn(u32, u32) -> [u8; 4],
    ) -> Vec<u8> {
        png_colour(width, height, 6, interlace, |x, y| texel(x, y).to_vec())
    }

    /// The same PNG writer for any eight-bit colour type: `6` is RGBA (what
    /// `png_of` writes), `2` is RGB and `0` is grey. `texel` returns one
    /// sample's channel bytes as that colour type writes them.
    fn png_colour(
        width: u32,
        height: u32,
        colour_type: u8,
        interlace: u8,
        texel: impl Fn(u32, u32) -> Vec<u8>,
    ) -> Vec<u8> {
        let mut raw = Vec::new();
        for y in 0..height {
            raw.push(0); // the filter byte: none
            for x in 0..width {
                raw.extend_from_slice(&texel(x, y));
            }
        }
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, colour_type, 0, 0, interlace]);
        let mut out = vec![137, 80, 78, 71, 13, 10, 26, 10];
        png_chunk(b"IHDR", &ihdr, &mut out);
        png_chunk(b"IDAT", &stored_zlib(&raw), &mut out);
        png_chunk(b"IEND", &[], &mut out);
        out
    }

    fn png_chunk(kind: &[u8; 4], data: &[u8], out: &mut Vec<u8>) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        // The CRC is not checked by minipng with default features.
        out.extend_from_slice(&[0, 0, 0, 0]);
    }

    fn stored_zlib(raw: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let mut at = 0usize;
        loop {
            let end = (at + 0xFFFF).min(raw.len());
            let block = &raw[at..end];
            at = end;
            let last = at >= raw.len();
            out.push(u8::from(last));
            let len = block.len() as u16;
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(!len).to_le_bytes());
            out.extend_from_slice(block);
            if last {
                break;
            }
        }
        out.extend_from_slice(&[0, 0, 0, 0]); // Adler-32, unchecked
        out
    }

    /// The repository's texture fixture's JSON text and BIN chunk, split at the
    /// lengths its container header states.
    fn texture_parts() -> (String, Vec<u8>) {
        let bytes = include_bytes!("../scenes/texture.glb");
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let bin_at = 20 + json_len;
        let bin_len = u32::from_le_bytes(bytes[bin_at..bin_at + 4].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[20..bin_at]).unwrap().to_owned();
        let bin = bytes[bin_at + 8..bin_at + 8 + bin_len].to_vec();
        (json, bin)
    }

    /// The repository's texture fixture with one JSON substring replaced, the
    /// container rebuilt so both chunk lengths follow the edit. The BIN chunk
    /// is the fixture's own: every test here changes the document only.
    fn texture_json(from: &str, to: &str) -> Vec<u8> {
        let (json, bin) = texture_parts();
        assert!(json.contains(from), "the fixture's JSON has {from:?}");
        glb(&json.replacen(from, to, 1), &bin)
    }

    /// A hand-built textured glb: one quad with POSITION and NORMAL (and
    /// TEXCOORD_0 when the spec asks for it), one material naming texture 0.
    /// Each switch is one refusal's only difference.
    struct TexSpec {
        /// One entry per image in the file's images array.
        images: Vec<Vec<u8>>,
        /// The mimeType written on every image.
        mime: &'static str,
        /// One mimeType per image, when the images are different formats (a
        /// WebP under `EXT_texture_webp` beside a PNG fallback). `None` writes
        /// `mime` on every image.
        image_mimes: Option<Vec<&'static str>>,
        /// A uri instead of an embedded bufferView (and no image bytes).
        uri: Option<String>,
        /// The sampler: None writes no samplers and no sampler on the texture;
        /// Some((json, index)) writes one sampler and names it by index.
        sampler: Option<(String, usize)>,
        /// TEXCOORD_0: None writes no attribute; Some((component, type, count))
        /// writes it and declares that pair (the bytes stay four VEC2 rows).
        uvs: Option<(u32, &'static str, usize)>,
        /// The image index the texture names; None writes no source.
        source: Option<usize>,
        /// The texture index the material names (the file always has one
        /// texture, so 1 is the out-of-range case).
        texture: usize,
        /// baseColorTexture.texCoord, when written.
        tex_coord: Option<usize>,
        /// Whether the material writes a `baseColorTexture` at all.
        base_color_texture: bool,
        /// The material's `baseColorFactor`, as the raw JSON value to write.
        /// `None` leaves the key out, which is glTF's default.
        factor: Option<String>,
        /// Whether the uri branch writes a `mimeType` beside the uri.
        uri_mime: bool,
        /// Whether the image writes BOTH a bufferView and the uri (glTF says
        /// one of them), with the embedded bytes still in the BIN chunk.
        uri_also_embedded: bool,
    }

    impl Default for TexSpec {
        fn default() -> TexSpec {
            TexSpec {
                images: vec![png_of(2, 2, 0, |x, y| {
                    if x == y {
                        [255, 0, 0, 255]
                    } else {
                        [0, 0, 255, 255]
                    }
                })],
                mime: "image/png",
                image_mimes: None,
                uri: None,
                sampler: Some((
                    r#"{"magFilter":9729,"minFilter":9729,"wrapS":33071,"wrapT":33071}"#.to_owned(),
                    0,
                )),
                uvs: Some((5126, "VEC2", 4)),
                source: Some(0),
                texture: 0,
                tex_coord: None,
                base_color_texture: true,
                factor: None,
                uri_mime: true,
                uri_also_embedded: false,
            }
        }
    }

    fn tex_glb(spec: &TexSpec) -> Vec<u8> {
        let positions: [[f32; 3]; 4] = [
            [-1.0, -1.0, 0.0],
            [-1.0, 1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
        ];
        let normals = [[0.0, 0.0, 1.0]; 4];
        let uvs: [[f32; 2]; 4] = [[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]];
        let indices: [u16; 6] = [0, 2, 1, 1, 2, 3];
        let mut bin: Vec<u8> = Vec::new();
        let mut views: Vec<(usize, usize)> = Vec::new();
        fn push(bin: &mut Vec<u8>, views: &mut Vec<(usize, usize)>, bytes: &[u8]) -> usize {
            while !bin.len().is_multiple_of(4) {
                bin.push(0);
            }
            let at = bin.len();
            bin.extend_from_slice(bytes);
            views.push((at, bytes.len()));
            views.len() - 1
        }
        let f32_bytes = |values: &Vec<f32>| -> Vec<u8> {
            values.iter().flat_map(|v| v.to_ne_bytes()).collect()
        };
        let position = push(
            &mut bin,
            &mut views,
            &f32_bytes(&positions.iter().flatten().copied().collect()),
        );
        let normal = push(
            &mut bin,
            &mut views,
            &f32_bytes(&normals.iter().flatten().copied().collect()),
        );
        let uv = push(
            &mut bin,
            &mut views,
            &f32_bytes(&uvs.iter().flatten().copied().collect()),
        );
        let index = push(
            &mut bin,
            &mut views,
            &indices
                .iter()
                .flat_map(|i| i.to_ne_bytes())
                .collect::<Vec<u8>>(),
        );
        let image_views: Vec<usize> = if spec.uri.is_some() && !spec.uri_also_embedded {
            Vec::new()
        } else {
            spec.images
                .iter()
                .map(|image| push(&mut bin, &mut views, image))
                .collect()
        };
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let (component, kind, count) = spec.uvs.unwrap_or((5126, "VEC2", 4));
        let attributes = match spec.uvs {
            Some(_) => {
                format!(r#"{{"POSITION":{position},"NORMAL":{normal},"TEXCOORD_0":{uv}}}"#)
            }
            None => format!(r#"{{"POSITION":{position},"NORMAL":{normal}}}"#),
        };
        let accessors = [
            format!(r#"{{"bufferView":{position},"componentType":5126,"count":4,"type":"VEC3"}}"#),
            format!(r#"{{"bufferView":{normal},"componentType":5126,"count":4,"type":"VEC3"}}"#),
            format!(
                r#"{{"bufferView":{uv},"componentType":{component},"count":{count},"type":"{kind}"}}"#
            ),
            format!(r#"{{"bufferView":{index},"componentType":5123,"count":6,"type":"SCALAR"}}"#),
        ]
        .join(",");
        let images = if let Some(uri) = spec.uri.as_deref() {
            // The uri is written into a JSON string: a backslash is its JSON
            // escape, so a Windows-style path in the spec reaches the reader as
            // the same text the spec named (and not as JSON's unescaping of it).
            let uri_json = uri.replace('\\', "\\\\");
            spec.images
                .iter()
                .enumerate()
                .map(|(image, _)| {
                    let mime = spec
                        .image_mimes
                        .as_ref()
                        .map_or(spec.mime, |mimes| mimes[image]);
                    if spec.uri_also_embedded {
                        format!(
                            r#"{{"bufferView":{},"mimeType":"{}","uri":"{uri_json}"}}"#,
                            image_views[image], mime,
                        )
                    } else if spec.uri_mime {
                        format!(r#"{{"uri":"{uri_json}","mimeType":"{mime}"}}"#)
                    } else {
                        format!(r#"{{"uri":"{uri_json}"}}"#)
                    }
                })
                .collect::<Vec<String>>()
                .join(",")
        } else {
            spec.images
                .iter()
                .zip(image_views.iter())
                .enumerate()
                .map(|(image, (_, view))| {
                    format!(
                        r#"{{"bufferView":{view},"mimeType":"{}"}}"#,
                        spec.image_mimes
                            .as_ref()
                            .map_or(spec.mime, |mimes| mimes[image])
                    )
                })
                .collect::<Vec<String>>()
                .join(",")
        };
        let samplers = match &spec.sampler {
            Some((text, _)) => format!(r#""samplers":[{text}],"#),
            None => String::new(),
        };
        let mut texture_fields: Vec<String> = Vec::new();
        if let Some(source) = spec.source {
            texture_fields.push(format!(r#""source":{source}"#));
        }
        if let Some((_, index)) = &spec.sampler {
            texture_fields.push(format!(r#""sampler":{index}"#));
        }
        let textures = format!(r#"[{{{}}}]"#, texture_fields.join(","));
        let tex_coord = match spec.tex_coord {
            Some(set) => format!(r#","texCoord":{set}"#),
            None => String::new(),
        };
        let mut pbr: Vec<String> = Vec::new();
        if spec.base_color_texture {
            pbr.push(format!(
                r#""baseColorTexture":{{"index":{}{tex_coord}}}"#,
                spec.texture
            ));
        }
        if let Some(factor) = &spec.factor {
            pbr.push(format!(r#""baseColorFactor":{factor}"#));
        }
        let base = pbr.join(",");
        let views_json = views
            .iter()
            .map(|(offset, length)| {
                format!(r#"{{"buffer":0,"byteOffset":{offset},"byteLength":{length}}}"#)
            })
            .collect::<Vec<String>>()
            .join(",");
        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"scenes":[{{"nodes":[0]}}],"nodes":[{{"mesh":0}}],"#,
                r#""meshes":[{{"primitives":[{{"attributes":{attributes},"indices":{index},"material":0}}]}}],"#,
                r#""materials":[{{"pbrMetallicRoughness":{{{base}}}}}],"#,
                r#"{samplers}"textures":{textures},"images":[{images}],"#,
                r#""accessors":[{accessors}],"bufferViews":[{views_json}],"buffers":[{{"byteLength":{length}}}]}}"#
            ),
            attributes = attributes,
            index = index,
            base = base,
            samplers = samplers,
            textures = textures,
            images = images,
            accessors = accessors,
            views_json = views_json,
            length = bin.len(),
        );
        glb(&json, &bin)
    }

    // The web component's own texture fixture: a quad with TEXCOORD_0, an 8x8
    // PNG whose 2x2-texel cells alternate red and blue, and a sampler asking
    // for clamp wrapping, LINEAR magnification and LINEAR_MIPMAP_LINEAR
    // minification. Every texel is checked, and the four around the centre are
    // two of each colour - what a LINEAR sample there averages into purple.
    //
    // MUT:gltf-texture-channels-swapped - swapping the decoded R and B bytes
    // reds the texel assertions (the checker has red and blue cells).
    #[test]
    fn the_texture_fixture_reads_its_eight_by_eight_checker() {
        let model = read_glb(include_bytes!("../scenes/texture.glb")).unwrap();
        assert!(model.skin.is_none(), "the quad carries no skin");
        assert_eq!(model.mesh.positions.len(), 4);
        assert_eq!(model.mesh.positions[0], [-1.0, -1.0, 0.0]);
        assert_eq!(model.mesh.normals, vec![[0.0, 0.0, 1.0]; 4]);
        assert_eq!(
            model.mesh.uvs,
            vec![[0.0, 0.0], [0.0, 1.0], [1.0, 0.0], [1.0, 1.0]]
        );
        assert_eq!(model.mesh.indices, vec![0, 2, 1, 1, 2, 3]);
        assert_eq!(
            model.base_color_factor,
            Some([1.0, 1.0, 1.0, 1.0]),
            "the fixture names a texture and no factor: glTF's default"
        );
        let texture = model.texture.unwrap();
        assert_eq!((texture.width, texture.height), (8, 8));
        assert_eq!(texture.pixels.len(), 8 * 8 * 4);
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 8 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..8 {
            for x in 0..8 {
                let expected = if ((x / 2) + (y / 2)) % 2 == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                assert_eq!(texel(x, y), expected, "texel ({x}, {y})");
            }
        }
        let around_centre = [texel(3, 3), texel(4, 3), texel(3, 4), texel(4, 4)];
        assert_eq!(
            around_centre
                .iter()
                .filter(|texel| **texel == [255, 0, 0, 255])
                .count(),
            2,
            "two red texels around the centre"
        );
        assert_eq!(
            around_centre
                .iter()
                .filter(|texel| **texel == [0, 0, 255, 255])
                .count(),
            2,
            "and two blue ones"
        );
        assert_eq!(texture.sampler.wrap_s, Wrap::ClampToEdge);
        assert_eq!(texture.sampler.wrap_t, Wrap::ClampToEdge);
        assert_eq!(texture.sampler.mag_filter, Filter::Linear);
        assert_eq!(texture.sampler.min_filter, MinFilter::LinearMipmapLinear);
        assert!(texture.sampler.min_filter.mipmapped());
    }

    // A JPEG image decodes through zune-jpeg to RGBA8. The fixture is a 4x4
    // baseline JPEG whose left half is red and right half blue after a lossy
    // round trip; JPEG's quantisation means whole-byte equality is not a
    // contract, so this reads the channel relation at every texel: the left
    // two columns keep red well above blue, the right two the reverse, and
    // every alpha is opaque (zune-jpeg returns RGB; the reader fills 255).
    //
    // MUT:jpeg-channels-swapped — writing B into R when widening reds the
    // left/right relations; MUT:jpeg-alpha-zero — pushing 0 instead of 255
    // reds the alpha assertion.
    #[test]
    fn a_jpeg_image_decodes_to_rgba8_with_its_channels_in_order() {
        let spec = TexSpec {
            images: vec![JPEG_4X4.to_vec()],
            mime: "image/jpeg",
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        let texture = model.texture.unwrap();
        assert_eq!((texture.width, texture.height), (4, 4));
        assert_eq!(texture.pixels.len(), 4 * 4 * 4);
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 4 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..4 {
            for x in 0..4 {
                let p = texel(x, y);
                assert_eq!(p[3], 255, "alpha at ({x}, {y}) is opaque");
                if x < 2 {
                    assert!(
                        p[0] > 200 && p[2] < 60,
                        "left half keeps red over blue at ({x}, {y}): {p:?}"
                    );
                } else {
                    assert!(
                        p[2] > 200 && p[0] < 60,
                        "right half keeps blue over red at ({x}, {y}): {p:?}"
                    );
                }
            }
        }
    }

    // A greyscale JPEG duplicates its luma on R, G and B (zune-jpeg's
    // Luma -> RGB conversion) and the reader adds the opaque alpha. The
    // fixture's luma rises left to right, so the first and last columns are
    // ordered and every texel's three channels agree.
    //
    // MUT:jpeg-grey-channel-dropped — copying only one channel of the
    // decoder's RGB into R and leaving G/B zero reds the channel equality.
    #[test]
    fn a_greyscale_jpeg_is_repeated_on_the_three_channels() {
        let spec = TexSpec {
            images: vec![JPEG_GREY_4X4.to_vec()],
            mime: "image/jpeg",
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!((texture.width, texture.height), (4, 4));
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 4 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..4 {
            for x in 0..4 {
                let p = texel(x, y);
                assert!(p[0] == p[1] && p[1] == p[2], "grey at ({x}, {y}): {p:?}");
                assert_eq!(p[3], 255, "opaque at ({x}, {y})");
            }
        }
        assert!(texel(0, 0)[0] < 20, "the dark column: {:?}", texel(0, 0));
        assert!(texel(3, 3)[0] > 130, "the bright column: {:?}", texel(3, 3));
    }

    // A JPEG past MAX_TEXTURE is refused from its header, before the decoder
    // allocates the pixel buffer; a corrupted one is refused by the decoder's
    // own error under the JPEG variant; and another format's bytes wearing
    // image/jpeg are refused by name too.
    //
    // MUT:jpeg-size-unchecked — dropping the MAX_TEXTURE pre-check lets
    // decode() allocate and decode past the budget; the test pins the
    // TooLargeImage refusal (zune's own 16384 limit names a different error);
    // MUT:jpeg-foreign-bytes-unmapped — not mapping the decoder error reds the
    // refusal.
    #[test]
    fn a_jpeg_this_reader_cannot_decode_is_refused_by_name() {
        let mut large = JPEG_4X4.to_vec();
        let sof = large
            .windows(4)
            .position(|window| window == [0xff, 0xc0, 0x00, 0x11])
            .unwrap();
        let side = (MAX_TEXTURE + 1) as u16;
        large[sof + 5..sof + 7].copy_from_slice(&side.to_be_bytes());
        large[sof + 7..sof + 9].copy_from_slice(&side.to_be_bytes());
        let spec = TexSpec {
            images: vec![large],
            mime: "image/jpeg",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TooLargeImage(0, MAX_TEXTURE + 1, MAX_TEXTURE + 1, MAX_TEXTURE)
        );
        let mut truncated = JPEG_4X4.to_vec();
        truncated.truncate(40);
        let spec = TexSpec {
            images: vec![truncated],
            mime: "image/jpeg",
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(error, GlbError::Jpeg(0, _)), "{error:?}");
        assert!(
            error
                .to_string()
                .starts_with("image 0's JPEG does not decode:"),
            "{error}"
        );
        let spec = TexSpec {
            images: vec![png_of(2, 2, 0, |_, _| [255, 0, 0, 255])],
            mime: "image/jpeg",
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(error, GlbError::Jpeg(0, _)), "{error:?}");
    }

    // baseColorFactor: the material's four linear numbers are read as written;
    // a material naming only a texture takes glTF's default [1,1,1,1]; a
    // material naming a factor but no texture still returns it with no
    // texture; a primitive with no material, or a material naming neither a
    // texture nor a factor, leaves the base colour to the document (`None`).
    //
    // MUT:factor-default-black — defaulting a texture-only material to
    // [0,0,0,1] reds the default assertion; MUT:factor-dropped — returning
    // None when only baseColorFactor is written reds the factor-only case.
    #[test]
    fn a_material_factor_is_read_with_the_specifications_default() {
        let spec = TexSpec {
            factor: Some("[0.5,0.25,0.75,0.5]".to_owned()),
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert_eq!(model.base_color_factor, Some([0.5, 0.25, 0.75, 0.5]));
        assert!(model.texture.is_some(), "the texture is still read");
        // Texture only: glTF's default factor is [1,1,1,1].
        let spec = TexSpec::default();
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert_eq!(model.base_color_factor, Some([1.0, 1.0, 1.0, 1.0]));
        // Factor only: no texture, and the factor still arrives.
        let spec = TexSpec {
            base_color_texture: false,
            factor: Some("[0.25,0.5,0.75,1]".to_owned()),
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert!(model.texture.is_none());
        assert_eq!(model.base_color_factor, Some([0.25, 0.5, 0.75, 1.0]));
        // A material naming neither: the document's colour stays the draw's.
        let spec = TexSpec {
            base_color_texture: false,
            factor: None,
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert!(model.texture.is_none());
        assert_eq!(model.base_color_factor, None);
        // No material at all.
        let bytes = tex_glb(&TexSpec::default());
        let without = blank(&bytes, r#","material":0"#);
        let model = read_glb(&without).unwrap();
        assert_eq!(model.base_color_factor, None);
    }

    // A baseColorFactor that is not four finite numbers is refused by name,
    // not read as the default: a typo would otherwise draw white silently.
    //
    // MUT:factor-malformed-as-default — returning [1,1,1,1] on a wrong-length
    // array reds the Malformed assertions.
    #[test]
    fn a_malformed_base_color_factor_is_refused_by_name() {
        for bad in [
            "[1,0.5,0.25]",
            "[1,0.5,0.25,1,0.5]",
            "[1,0.5,\"0.25\",1]",
            "[1,0.5,null,1]",
            "{\"r\":1}",
            "[1e400,1,1,1]",
        ] {
            let spec = TexSpec {
                factor: Some(bad.to_owned()),
                ..TexSpec::default()
            };
            let error = read_glb(&tex_glb(&spec)).unwrap_err();
            assert_eq!(error, GlbError::Malformed("baseColorFactor"), "{bad}");
            assert!(error.to_string().contains("baseColorFactor"), "{error}");
        }
    }

    // The committed JPEG fixture: the same 4x4 image embedded in a glb by
    // tools/make_glb.py. This proves the chain from `images[]` through
    // `mimeType: "image/jpeg"` to RGBA8, and that the fixture is the image the
    // assertions above describe: after a lossy round trip the left half is
    // red, the right half blue, alpha opaque everywhere.
    //
    // MUT:jpeg-fixture-mime-png — writing mimeType image/png in make_glb.py
    // (and regenerating the file) reds this with NotPng before the pixels are
    // read.
    #[test]
    fn the_jpeg_texture_fixture_decodes_its_four_by_four_image() {
        let model = read_glb(include_bytes!("../scenes/texture-jpeg.glb")).unwrap();
        assert!(model.skin.is_none(), "the quad carries no skin");
        assert_eq!(model.mesh.positions.len(), 4);
        assert_eq!(
            model.base_color_factor,
            Some([1.0, 1.0, 1.0, 1.0]),
            "a texture-only material takes glTF's default factor"
        );
        let texture = model.texture.unwrap();
        assert_eq!((texture.width, texture.height), (4, 4));
        assert_eq!(texture.pixels.len(), 4 * 4 * 4);
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 4 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..4 {
            for x in 0..4 {
                let p = texel(x, y);
                assert_eq!(p[3], 255, "alpha at ({x}, {y}) is opaque");
                assert!(
                    if x < 2 {
                        p[0] > 200 && p[2] < 60
                    } else {
                        p[2] > 200 && p[0] < 60
                    },
                    "JPEG loses detail but not the side's colour at ({x}, {y}): {p:?}"
                );
            }
        }
    }

    // The committed factor fixture writes `baseColorFactor: [0.5, 0.25, 0.75,
    // 0.5]` on its material beside the checker texture. The four numbers come
    // back exactly (these four are exact in binary f32), with the texture still
    // decoded.
    //
    // MUT:factor-fixture-ignored — returning the default [1,1,1,1] for a
    // written factor reds this.
    #[test]
    fn the_factor_fixture_reads_its_written_base_color_factor() {
        let model = read_glb(include_bytes!("../scenes/texture-factor.glb")).unwrap();
        assert_eq!(model.base_color_factor, Some([0.5, 0.25, 0.75, 0.5]));
        let texture = model.texture.unwrap();
        assert_eq!((texture.width, texture.height), (8, 8));
    }

    // The committed PBR fixture: a quad whose material fills all five texture
    // slots. Every slot's image is distinct and every factor is written, so a
    // reader that dropped a slot, swapped two images or defaulted a factor
    // cannot pass. The metallic-roughness map keeps its RGBA bytes (the shader
    // reads G roughness / B metallic — see `glsl`); the normal and occlusion
    // maps are linear data, and the emissive map is the sRGB slot the GPU
    // uploads with `SRGB8_ALPHA8` (see `gl`).
    //
    // MUT:gltf-pbr-mr-texture-dropped — answering `metallic_roughness.texture`
    // as None reds the texture assertion; MUT:gltf-pbr-factors-defaulted —
    // returning 1.0/1.0 instead of the written values reds the factor
    // assertions; MUT:gltf-pbr-emissive-factor-dropped — defaulting
    // `emissive_factor` to [0,0,0] reds the emissive assertion;
    // MUT:gltf-pbr-normal-scale-dropped — defaulting the scale to 1.0 reds
    // 0.5; MUT:gltf-pbr-occlusion-strength-dropped — the same on 0.75.
    #[test]
    fn the_pbr_fixture_reads_every_slot_and_its_factors() {
        let model = read_glb(include_bytes!("../scenes/pbr.glb")).unwrap();
        assert_eq!(model.base_color_factor, Some([0.5, 0.5, 0.5, 1.0]));
        let base = model.texture.unwrap();
        assert_eq!((base.width, base.height), (8, 8));
        let metallic_roughness = model.metallic_roughness.unwrap();
        assert_eq!(metallic_roughness.metallic_factor, 0.5);
        assert_eq!(metallic_roughness.roughness_factor, 0.25);
        let mr = metallic_roughness.texture.unwrap();
        assert_eq!((mr.width, mr.height), (1, 1));
        assert_eq!(
            mr.pixels,
            vec![0, 64, 128, 255],
            "R unused, G roughness, B metallic, A opaque"
        );
        let normal = model.normal_texture.unwrap();
        assert_eq!(normal.scale, 0.5);
        assert_eq!((normal.texture.width, normal.texture.height), (1, 1));
        assert_eq!(normal.texture.pixels, vec![128, 128, 255, 255]);
        let occlusion = model.occlusion_texture.unwrap();
        assert_eq!(occlusion.strength, 0.75);
        assert_eq!((occlusion.texture.width, occlusion.texture.height), (1, 1));
        assert_eq!(occlusion.texture.pixels, vec![64, 32, 64, 255]);
        let emissive = model.emissive_texture.unwrap();
        assert_eq!((emissive.width, emissive.height), (1, 1));
        assert_eq!(emissive.pixels, vec![0, 255, 0, 255]);
        assert_eq!(model.emissive_factor, [0.5, 0.25, 0.125]);
    }

    // A material that exists ALWAYS answers a metallic-roughness pair, glTF's
    // 1.0 defaults included; the pair is `None` only for a file with no
    // material at all (the cube), which is what keeps that scene's document
    // `metallic`/`roughness` untouched. The other slots default the same way —
    // the 1.0 normal scale and occlusion strength, the [0,0,0] emissive
    // factor.
    //
    // MUT:gltf-pbr-material-pair-missing — answering `None` for a material
    // that names no pair reds the Some(1.0, 1.0) assertion below.
    // MUT:gltf-pbr-factor-default-zero — defaulting a texture-only pair to 0.0
    // instead of glTF's 1.0 reds the texture-only assertion.
    #[test]
    fn a_material_with_no_pbr_pair_keeps_the_document_values() {
        // texture.glb writes metallicFactor 0 and roughnessFactor 0.8.
        let model = read_glb(include_bytes!("../scenes/texture.glb")).unwrap();
        assert_eq!(
            model.metallic_roughness,
            Some(MetallicRoughness {
                texture: None,
                metallic_factor: 0.0,
                roughness_factor: 0.8,
            })
        );
        // Removing both factors from a material that still exists answers
        // glTF's 1.0/1.0 — not the document's pair: only a file with no
        // material at all hands the pair to the document.
        let bytes = texture_json(r#","metallicFactor":0.0,"roughnessFactor":0.8"#, "");
        let model = read_glb(&bytes).unwrap();
        assert_eq!(
            model.metallic_roughness,
            Some(MetallicRoughness {
                texture: None,
                metallic_factor: 1.0,
                roughness_factor: 1.0,
            }),
            "a material with no pair takes glTF's defaults"
        );
        assert!(model.texture.is_some(), "the base colour is still read");
        assert_eq!(model.normal_texture, None);
        assert_eq!(model.occlusion_texture, None);
        assert_eq!(model.emissive_texture, None);
        assert_eq!(model.emissive_factor, [0.0, 0.0, 0.0]);
        // One factor written: the other takes glTF's 1.0 default.
        let bytes = texture_json(
            r#""metallicFactor":0.0,"roughnessFactor":0.8"#,
            r#""metallicFactor":0.5"#,
        );
        let model = read_glb(&bytes).unwrap();
        let metallic_roughness = model.metallic_roughness.unwrap();
        assert_eq!(
            (
                metallic_roughness.metallic_factor,
                metallic_roughness.roughness_factor
            ),
            (0.5, 1.0)
        );
        assert!(metallic_roughness.texture.is_none());
        // A material naming only the four new slots (no base colour at all):
        // each resolves through the same chain, and the defaults are glTF's.
        let bytes = texture_json(
            r#""pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0.0,"roughnessFactor":0.8}}"#,
            r#""pbrMetallicRoughness":{"metallicRoughnessTexture":{"index":0}},"normalTexture":{"index":0},"occlusionTexture":{"index":0},"emissiveTexture":{"index":0},"emissiveFactor":[0.25,0.5,0.75]}"#,
        );
        let model = read_glb(&bytes).unwrap();
        assert!(model.texture.is_none(), "no baseColorTexture");
        assert_eq!(model.base_color_factor, None);
        let metallic_roughness = model.metallic_roughness.unwrap();
        assert_eq!(
            (
                metallic_roughness.metallic_factor,
                metallic_roughness.roughness_factor
            ),
            (1.0, 1.0),
            "a texture-only pair takes glTF's 1.0 defaults"
        );
        let mr_texture = metallic_roughness.texture.unwrap();
        assert_eq!((mr_texture.width, mr_texture.height), (8, 8));
        let normal = model.normal_texture.unwrap();
        assert_eq!(normal.scale, 1.0, "glTF's default scale");
        assert_eq!(normal.texture.pixels, mr_texture.pixels);
        let occlusion = model.occlusion_texture.unwrap();
        assert_eq!(occlusion.strength, 1.0, "glTF's default strength");
        assert_eq!(occlusion.texture.pixels, mr_texture.pixels);
        let emissive = model.emissive_texture.unwrap();
        assert_eq!(emissive.pixels, mr_texture.pixels);
        assert_eq!(model.emissive_factor, [0.25, 0.5, 0.75]);
    }

    // Each new slot's texture reference goes through the same chain as the
    // base colour: a reference with no index is `TextureIndex(material,
    // slot)`, a non-zero `texCoord` is `TexCoordSet(material, slot, set)`, a
    // texture index past the textures list is `TextureMissing`, and a slot
    // whose primitive has no TEXCOORD_0 is `TextureWithoutUv` — with the field
    // named so a typo in a file is told which slot it broke.
    //
    // MUT:gltf-pbr-slot-index-defaulted — defaulting a missing index to 0 reds
    // the TextureIndex assertions; MUT:gltf-pbr-texcoord-ignored — dropping the
    // texCoord check reds the TexCoordSet ones.
    #[test]
    fn a_new_slot_with_no_index_or_another_uv_set_is_refused_by_name() {
        for slot in [
            "metallicRoughnessTexture",
            "normalTexture",
            "occlusionTexture",
            "emissiveTexture",
        ] {
            let error = read_glb(&inject(slot, "{}")).unwrap_err();
            assert_eq!(error, GlbError::TextureIndex(0, slot), "{slot}");
            assert!(
                error.to_string().contains(slot),
                "the refusal names {slot}: {error}"
            );
            let error = read_glb(&inject(slot, r#"{"index":0,"texCoord":1}"#)).unwrap_err();
            assert_eq!(error, GlbError::TexCoordSet(0, slot, 1), "{slot}");
            assert!(
                error.to_string().contains(slot),
                "the refusal names {slot}: {error}"
            );
            assert_eq!(
                read_glb(&inject(slot, r#"{"index":9}"#)).unwrap_err(),
                GlbError::TextureMissing(0, 9),
                "{slot}"
            );
        }
    }

    // A new slot with no TEXCOORD_0 on the primitive is refused as the pair it
    // is, exactly like a base-color texture without coordinates; the same file
    // with the attribute present reads its one slot.
    //
    // MUT:texture-without-uv-accepted — dropping the has_uv check reds this.
    #[test]
    fn a_new_slot_texture_without_texcoord_is_refused_by_name() {
        for slot in [
            "metallicRoughnessTexture",
            "normalTexture",
            "occlusionTexture",
            "emissiveTexture",
        ] {
            let bytes = inject(slot, r#"{"index":0}"#);
            assert_eq!(
                read_glb(&without_uv(&bytes)).unwrap_err(),
                GlbError::TextureWithoutUv(slot),
                "{slot} without TEXCOORD_0"
            );
            let model = read_glb(&bytes).unwrap();
            assert!(model.texture.is_none(), "this file names no base colour");
            // A material that exists always answers a metallic-roughness pair
            // (glTF's 1.0/1.0 when it names none), so count the pair's TEXTURE
            // — the slot the loop reached — beside the other three.
            assert_eq!(
                model
                    .metallic_roughness
                    .as_ref()
                    .is_some_and(|pair| pair.texture.is_some()) as usize
                    + model.normal_texture.is_some() as usize
                    + model.occlusion_texture.is_some() as usize
                    + model.emissive_texture.is_some() as usize,
                1,
                "{slot} is the file's one slot"
            );
        }
    }

    /// The same glb with its `pbrMetallicRoughness` block emptied and one new
    /// slot written into the material carrying the reference JSON: the
    /// metallic-roughness one lives in `pbrMetallicRoughness`, the other three
    /// on the material itself. Emptying the base colour keeps its refusal (or
    /// its texture) from standing in the way of the slot under test.
    fn inject(slot: &str, reference: &str) -> Vec<u8> {
        let bytes = texture_json(
            r#""pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicFactor":0.0,"roughnessFactor":0.8}"#,
            r#""pbrMetallicRoughness":{}"#,
        );
        if slot == "metallicRoughnessTexture" {
            edit_glb(
                &bytes,
                r#""pbrMetallicRoughness":{}"#,
                &format!(r#""pbrMetallicRoughness":{{"{slot}":{reference}}}"#),
            )
        } else {
            edit_glb(
                &bytes,
                r#""pbrMetallicRoughness":{}}"#,
                &format!(r#""pbrMetallicRoughness":{{}},"{slot}":{reference}}}"#),
            )
        }
    }

    /// The same glb with its primitive's `TEXCOORD_0` attribute removed.
    fn without_uv(bytes: &[u8]) -> Vec<u8> {
        blank(bytes, r#","TEXCOORD_0":2"#)
    }

    /// Replace one JSON substring in an arbitrary glb, rebuilding the container
    /// so both chunk lengths follow the edit.
    fn edit_glb(bytes: &[u8], from: &str, to: &str) -> Vec<u8> {
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let bin_at = 20 + json_len;
        let bin_len = u32::from_le_bytes(bytes[bin_at..bin_at + 4].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[20..bin_at]).unwrap();
        assert!(json.contains(from), "the glb's JSON has {from:?}");
        let bin = &bytes[bin_at + 8..bin_at + 8 + bin_len];
        glb(&json.replacen(from, to, 1), bin)
    }

    // A factor that is present but is not the number or array glTF's schema
    // calls for is refused by name, not read as the default: a typo would
    // otherwise draw a matte dielectric where the file meant a polished metal.
    //
    // MUT:gltf-pbr-factor-malformed-as-default — a wrong-length or non-number
    // `emissiveFactor` answered as [0,0,0] reds the emissive rows;
    // MUT:gltf-pbr-scalar-malformed-as-default — a string `metallicFactor` /
    // scale / strength read as absent reds those rows.
    #[test]
    fn a_malformed_pbr_factor_is_refused_by_name() {
        let cases = [
            (
                r#""metallicFactor":0.0"#,
                r#""metallicFactor":"0.5""#,
                "metallicFactor",
            ),
            (
                r#""roughnessFactor":0.8"#,
                r#""roughnessFactor":null"#,
                "roughnessFactor",
            ),
            (
                r#""roughnessFactor":0.8}"#,
                r#""roughnessFactor":0.8},"normalTexture":{"index":0,"scale":"0.5"}"#,
                "normalTexture.scale",
            ),
            (
                r#""roughnessFactor":0.8}"#,
                r#""roughnessFactor":0.8},"occlusionTexture":{"index":0,"strength":true}"#,
                "occlusionTexture.strength",
            ),
            (
                r#""roughnessFactor":0.8}"#,
                r#""roughnessFactor":0.8},"emissiveFactor":[0.5,0.25]"#,
                "emissiveFactor",
            ),
            (
                r#""roughnessFactor":0.8}"#,
                r#""roughnessFactor":0.8},"emissiveFactor":[0.5,0.25,"0.125"]"#,
                "emissiveFactor",
            ),
            (
                r#""roughnessFactor":0.8}"#,
                r#""roughnessFactor":0.8},"emissiveFactor":[1e400,0.25,0.125]"#,
                "emissiveFactor",
            ),
        ];
        for (from, to, field) in cases {
            let error = read_glb(&texture_json(from, to)).unwrap_err();
            assert_eq!(error, GlbError::Malformed(field), "{from:?} -> {to:?}");
            assert!(
                error.to_string().contains(field),
                "the message names {field}: {error}"
            );
        }
    }

    // minipng widens the other eight-bit PNG colour types to RGBA8 too: a
    // colour-type-2 (RGB) image gains an opaque alpha, so an RGB image in a
    // glb's images array reaches `texImage2D` in the one layout it takes.
    //
    // MUT:png-rgba8-conversion-dropped — skipping convert_to_rgba8bpc leaves
    // twelve packed RGB bytes and reds the RGBA8 length self-check.
    #[test]
    fn an_rgb_png_is_widened_to_rgba8() {
        let rgb = png_colour(2, 2, 2, 0, |x, y| match (x, y) {
            (0, 0) => vec![255, 0, 0],
            (1, 0) => vec![0, 255, 0],
            (0, 1) => vec![0, 0, 255],
            _ => vec![255, 255, 255],
        });
        let spec = TexSpec {
            images: vec![rgb],
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(
            texture.pixels,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255
            ]
        );
    }

    // And a colour-type-0 (grey) sample is repeated on R, G and B with an
    // opaque alpha, byte for byte in the fixture's row order.
    //
    // MUT:png-rgba8-conversion-dropped — the packed grey bytes are four long
    // and red this assertion through the RGBA8 length self-check as well.
    #[test]
    fn a_grey_png_is_widened_to_rgba8() {
        let grey = png_colour(2, 2, 0, 0, |x, y| {
            vec![match (x, y) {
                (0, 0) => 0,
                (1, 0) => 85,
                (0, 1) => 170,
                _ => 255,
            }]
        });
        let spec = TexSpec {
            images: vec![grey],
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(
            texture.pixels,
            vec![
                0, 0, 0, 255, 85, 85, 85, 255, 170, 170, 170, 255, 255, 255, 255, 255
            ]
        );
    }

    // A texture that names no sampler takes the specification's answer:
    // repeat wrapping and auto filtering, which is REPEAT + LINEAR_MIPMAP_LINEAR
    // + LINEAR. A reader that defaulted the min filter to plain LINEAR would
    // leave a file whose sampler is omitted without the mip chain it implies.
    //
    // MUT:sampler-default-plain-linear - defaulting min_filter to Linear reds
    // the default assertion and mipmapped().
    #[test]
    fn a_missing_sampler_takes_the_specifications_defaults() {
        let spec = TexSpec {
            sampler: None,
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!(texture.sampler, Sampler::default());
        assert_eq!(texture.sampler.wrap_s, Wrap::Repeat);
        assert_eq!(texture.sampler.wrap_t, Wrap::Repeat);
        assert_eq!(texture.sampler.min_filter, MinFilter::LinearMipmapLinear);
        assert_eq!(texture.sampler.mag_filter, Filter::Linear);
        // And a sampler that writes only one field keeps the defaults for the
        // other three.
        let spec = TexSpec {
            sampler: Some((r#"{"wrapS":33071}"#.to_owned(), 0)),
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!(texture.sampler.wrap_s, Wrap::ClampToEdge);
        assert_eq!(texture.sampler.wrap_t, Wrap::Repeat);
        assert_eq!(texture.sampler.min_filter, MinFilter::LinearMipmapLinear);
        assert_eq!(texture.sampler.mag_filter, Filter::Linear);
    }

    // Every wrap value and both plain filters glTF names are read as
    // themselves, including a file that mixes clamp on one axis with repeat on
    // the other.
    #[test]
    fn every_sampler_wrap_and_plain_filter_is_read() {
        let cases = [
            (
                r#"{"wrapS":33071,"wrapT":33071,"magFilter":9728,"minFilter":9728}"#,
                Wrap::ClampToEdge,
                Wrap::ClampToEdge,
                Filter::Nearest,
                MinFilter::Nearest,
            ),
            (
                r#"{"wrapS":10497,"wrapT":33071,"magFilter":9729,"minFilter":9729}"#,
                Wrap::Repeat,
                Wrap::ClampToEdge,
                Filter::Linear,
                MinFilter::Linear,
            ),
            (
                r#"{"wrapS":33071,"wrapT":10497,"magFilter":9728,"minFilter":9987}"#,
                Wrap::ClampToEdge,
                Wrap::Repeat,
                Filter::Nearest,
                MinFilter::LinearMipmapLinear,
            ),
        ];
        for (text, wrap_s, wrap_t, mag, min) in cases {
            let spec = TexSpec {
                sampler: Some((text.to_owned(), 0)),
                ..TexSpec::default()
            };
            let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
            assert_eq!(texture.sampler.wrap_s, wrap_s, "{text}");
            assert_eq!(texture.sampler.wrap_t, wrap_t, "{text}");
            assert_eq!(texture.sampler.mag_filter, mag, "{text}");
            assert_eq!(texture.sampler.min_filter, min, "{text}");
        }
    }

    // All four mipmapped minification filters are distinct values, not folded
    // into one another: each is its own enum variant and each answers mipmapped.
    //
    // MUT:min-filter-ignores-mipmap - reading only the nearest/linear bit reds
    // the four-way assertion (9984 and 9986 would both read Nearest).
    #[test]
    fn each_mipmapped_min_filter_is_its_own_value() {
        let cases = [
            (9984, MinFilter::NearestMipmapNearest),
            (9985, MinFilter::LinearMipmapNearest),
            (9986, MinFilter::NearestMipmapLinear),
            (9987, MinFilter::LinearMipmapLinear),
        ];
        for (value, expected) in cases {
            let text = format!(r#"{{"minFilter":{value}}}"#);
            let spec = TexSpec {
                sampler: Some((text, 0)),
                ..TexSpec::default()
            };
            let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
            assert_eq!(texture.sampler.min_filter, expected, "{value}");
            assert!(expected.mipmapped(), "{value} asks for a mip chain");
        }
        assert!(!MinFilter::Nearest.mipmapped());
        assert!(!MinFilter::Linear.mipmapped());
    }

    // The chain from material to pixels: pbrMetallicRoughness.baseColorTexture
    // names a texture, that texture's source names an image, and the pixels are
    // that image's. Two same-sized images of different colours make every link
    // of the chain observable: a reader that decoded image 0, or that ignored
    // source, would answer green instead of blue.
    //
    // MUT:gltf-texture-source-ignored - always decoding images[0] reds this.
    #[test]
    fn the_material_chain_reads_the_texture_and_image_it_names() {
        let first = png_of(2, 2, 0, |_, _| [0, 255, 0, 255]);
        let second = png_of(2, 2, 0, |_, _| [0, 0, 255, 255]);
        let spec = TexSpec {
            images: vec![first, second],
            source: Some(1),
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!(texture.pixels, [0u8, 0, 255, 255].repeat(4));
        // And with source 0, the same file answers the first image.
        let spec = TexSpec {
            images: vec![
                png_of(2, 2, 0, |_, _| [0, 255, 0, 255]),
                png_of(2, 2, 0, |_, _| [0, 0, 255, 255]),
            ],
            source: Some(0),
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!(texture.pixels, [0u8, 255, 0, 255].repeat(4));
        // A primitive that names no material reads no texture at all.
        let bytes = tex_glb(&TexSpec::default());
        let without = blank(&bytes, r#","material":0"#);
        assert!(read_glb(&without).unwrap().texture.is_none());
    }

    // An image named by a relative `uri` is a file beside the glb, not bytes in
    // it: the reader records the material slot, the relative path, the declared
    // mimeType and the sampler, leaves the slot empty, and fetches nothing
    // itself. `install_external_images` fills the slot once the caller arrives
    // with the file.
    //
    // MUT:external-uri-not-recorded - dropping the uri branch reds this as
    // `ImageWithoutData(0)`; MUT:external-sampler-not-carried - recording the
    // default sampler instead of the file's reds the sampler assertion;
    // MUT:external-mime-dropped - recording `None` for a declared
    // `image/png` reds the second model's mime assertion.

    // The OTHER four material slots also record an external uri — and carry
    // their own `scale`/`strength` — through `read_material`, not only through
    // a hand-built `ExternalImage`. Until this test the external case for
    // `read_material`'s normal/occlusion scale had no coverage: replacing the
    // `scale` it records with 1.0 stayed green.
    //
    // MUT:external-slot-scale-dropped — recording `scale: 1.0` for an external
    // normal texture reds the scale assertion; MUT:external-slot-dropped —
    // skipping any of the four slots reds their assertions;
    // MUT:external-strength-dropped — recording `strength: 1.0` reds the
    // occlusion assertion.
    #[test]
    fn an_external_uri_reaches_every_material_slot_with_its_scale_and_strength() {
        // One image (a uri), one texture, and a material that names the same
        // texture in all five slots. The scale/strength are deliberately not
        // 1.0 so a dropped read is visible. The material JSON is grown by
        // rebuilding the container through `glb(json, bin)` (a byte-level
        // patch cannot grow the JSON chunk).
        let spec = TexSpec {
            images: vec![png_of(2, 2, 0, |_, _| [1, 2, 3, 255])],
            uri: Some("albedo.png".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        };
        let bytes = tex_glb(&spec);
        // Pull the two chunks out of the container and rebuild with a longer
        // material.
        let json_len = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[20..20 + json_len]).unwrap();
        let bin_at = 20 + json_len + 8;
        let bin = &bytes[bin_at..];
        let needle = r#""pbrMetallicRoughness":{"baseColorTexture":{"index":0}}"#;
        let replacement = r#""pbrMetallicRoughness":{"baseColorTexture":{"index":0},"metallicRoughnessTexture":{"index":0}},"normalTexture":{"index":0,"scale":0.5},"occlusionTexture":{"index":0,"strength":0.75},"emissiveTexture":{"index":0}"#;
        assert!(
            json.contains(needle),
            "the base-colour material is in the glb"
        );
        let rewritten = glb(&json.replace(needle, replacement), bin);
        let model = read_glb(&rewritten).unwrap();
        assert_eq!(model.external_images.len(), 5, "five slots, five entries");
        let slot_of = |predicate: &dyn Fn(&ImageSlot) -> bool| -> &ExternalImage {
            model
                .external_images
                .iter()
                .find(|entry| predicate(&entry.slot))
                .expect("the slot is recorded")
        };
        assert_eq!(
            slot_of(&|slot| *slot == ImageSlot::BaseColor).uri,
            "albedo.png"
        );
        assert_eq!(
            slot_of(&|slot| *slot == ImageSlot::MetallicRoughness).uri,
            "albedo.png"
        );
        assert_eq!(
            slot_of(&|slot| matches!(slot, ImageSlot::Normal { .. })).slot,
            ImageSlot::Normal { scale: 0.5 },
            "the external normal texture keeps its scale"
        );
        assert_eq!(
            slot_of(&|slot| matches!(slot, ImageSlot::Occlusion { .. })).slot,
            ImageSlot::Occlusion { strength: 0.75 },
            "the external occlusion texture keeps its strength"
        );
        assert_eq!(
            slot_of(&|slot| *slot == ImageSlot::Emissive).uri,
            "albedo.png"
        );
    }

    #[test]
    fn an_external_image_uri_is_recorded_for_the_caller() {
        let spec = TexSpec {
            uri: Some("albedo.png".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert!(model.texture.is_none(), "the image is not in the glb");
        assert_eq!(model.external_images.len(), 1);
        let entry = &model.external_images[0];
        assert_eq!(entry.image, 0);
        assert_eq!(entry.uri, "albedo.png");
        assert_eq!(entry.slot, ImageSlot::BaseColor);
        assert_eq!(entry.mime, None, "no mimeType: the fetched bytes decide");
        assert_eq!(
            entry.sampler,
            Sampler {
                wrap_s: Wrap::ClampToEdge,
                wrap_t: Wrap::ClampToEdge,
                min_filter: MinFilter::Linear,
                mag_filter: Filter::Linear,
            },
            "the file's own sampler rides along"
        );
        // A declared mimeType is carried to the decode.
        let declared = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.png".to_string()),
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(declared.external_images[0].mime, Some("image/png"));
        // Installing the file fills the slot with the file's pixels, decoded by
        // the same chain an embedded image takes.
        let image = png_of(2, 2, 0, |x, y| {
            if x == y {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            }
        });
        let spec = TexSpec {
            images: vec![image.clone()],
            uri: Some("albedo.png".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        };
        let mut model = read_glb(&tex_glb(&spec)).unwrap();
        install_external_images(&mut model, &[image]).unwrap();
        let texture = model.texture.expect("the installed image");
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(
            texture.pixels,
            vec![
                255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255
            ]
        );
        // The entry stays as provenance: the file still says the image was
        // external.
        assert_eq!(model.external_images.len(), 1);
    }

    // A `uri` is a relative path inside the glb's own directory and nothing
    // else. Every way out is refused by name before the slot is recorded.
    //
    // MUT:external-uri-absolute-accepted - dropping the absolute test reads
    // `/etc/passwd` as a relative path (no `..` segment) and reds the four
    // absolute cases; MUT:external-uri-traversal-accepted - dropping the `..`
    // test reds `../albedo.png`; MUT:external-uri-percent-not-decoded -
    // dropping the `%2e` expansion reds the two percent-encoded cases;
    // MUT:external-uri-scheme-accepted - dropping the scheme test records
    // `https://...` and reds the two scheme cases. (A `data:` URI is not a
    // path and never reaches this check; the data-URI tests cover that.)
    #[test]
    fn a_uri_that_leaves_the_glbs_directory_is_refused_by_name() {
        let cases = [
            (
                "/etc/passwd",
                GlbError::ExternalUriAbsolute(0, "/etc/passwd".into()),
            ),
            (
                "//mirror.example/albedo.png",
                GlbError::ExternalUriAbsolute(0, "//mirror.example/albedo.png".into()),
            ),
            (
                r"\\server\share\albedo.png",
                GlbError::ExternalUriAbsolute(0, r"\\server\share\albedo.png".into()),
            ),
            (
                "C:/albedo.png",
                GlbError::ExternalUriAbsolute(0, "C:/albedo.png".into()),
            ),
            (
                "../albedo.png",
                GlbError::ExternalUriTraversal(0, "../albedo.png".into()),
            ),
            (
                "textures/../../secret.png",
                GlbError::ExternalUriTraversal(0, "textures/../../secret.png".into()),
            ),
            (
                r"textures\..\secret.png",
                GlbError::ExternalUriTraversal(0, r"textures\..\secret.png".into()),
            ),
            (
                "%2e%2e/albedo.png",
                GlbError::ExternalUriTraversal(0, "%2e%2e/albedo.png".into()),
            ),
            (
                "%2E%2e%2Falbedo.png",
                GlbError::ExternalUriTraversal(0, "%2E%2e%2Falbedo.png".into()),
            ),
            // WHATWG URL parsing trims leading/trailing C0-or-space and strips
            // TAB/LF/CR anywhere before it looks at the scheme or the path. A
            // checker that only looked at the raw text let all four of these
            // through — each looks relative here and absolute (or a traversal)
            // to the browser that fetches it.
            (
                " /etc/passwd",
                GlbError::ExternalUriAbsolute(0, "/etc/passwd".into()),
            ),
            (
                "\t//evil.example/x",
                GlbError::ExternalUriAbsolute(0, "//evil.example/x".into()),
            ),
            (
                "glb/.\t./secret.png",
                GlbError::ExternalUriTraversal(0, "glb/../secret.png".into()),
            ),
            (
                "glb/..\n/secret.png",
                GlbError::ExternalUriTraversal(0, "glb/../secret.png".into()),
            ),
            (
                "https://example.invalid/albedo.png",
                GlbError::ExternalUriScheme(0, "https://example.invalid/albedo.png".into()),
            ),
            (
                "file:///etc/passwd",
                GlbError::ExternalUriScheme(0, "file:///etc/passwd".into()),
            ),
        ];
        for (uri, expected) in cases {
            let spec = TexSpec {
                uri: Some(uri.to_string()),
                uri_mime: false,
                ..TexSpec::default()
            };
            assert_eq!(read_glb(&tex_glb(&spec)).unwrap_err(), expected, "{uri}");
        }
        // An empty uri is nothing to fetch, and a request for it would mean the
        // page itself.
        let spec = TexSpec {
            uri: Some("".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::Malformed("image.uri")
        );
        // Relative paths are read, including a subdirectory and a percent
        // escape that is not a traversal.
        for uri in [
            "albedo.png",
            "textures/albedo.png",
            "textures/./albedo.png",
            "textures%2Falbedo.png",
            "my..albedo.png",
        ] {
            let spec = TexSpec {
                uri: Some(uri.to_string()),
                uri_mime: false,
                ..TexSpec::default()
            };
            let model = read_glb(&tex_glb(&spec)).unwrap();
            assert_eq!(model.external_images[0].uri, uri, "{uri}");
        }
    }

    // glTF says an image is embedded OR a uri (`oneOf`). A file that writes
    // both is read as the embedded image - the order three.js's loader checks -
    // so the pixels in the glb are what is drawn and no external file is
    // requested.
    //
    // MUT:external-uri-wins-when-both - checking the uri before the bufferView
    // reds this: the slot would be emptied and the uri queued.
    #[test]
    fn an_image_with_both_a_buffer_view_and_a_uri_is_read_embedded() {
        let spec = TexSpec {
            uri: Some("albedo.png".to_string()),
            uri_also_embedded: true,
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert!(
            model.external_images.is_empty(),
            "the uri is not fetched beside a bufferView"
        );
        let texture = model.texture.expect("the embedded image is what is drawn");
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(&texture.pixels[..4], &[255, 0, 0, 255]);
        // The same rule covers a data URI: the embedded bytes are the image,
        // and the URI beside them is not decoded (or even read).
        let spec = TexSpec {
            uri: Some("data:not-a-uri".to_string()),
            uri_also_embedded: true,
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        assert!(model.external_images.is_empty());
        assert_eq!(model.texture.unwrap().width, 2);
    }

    /// A model with no mesh and no animations: the shape
    /// `install_external_images` writes into, so a slot test can check one
    /// insertion at a time.
    fn bare_model(external_images: Vec<ExternalImage>) -> Model {
        Model {
            mesh: Mesh {
                positions: Vec::new(),
                normals: Vec::new(),
                uvs: Vec::new(),
                indices: Vec::new(),
                morph_targets: Vec::new(),
                joints: Vec::new(),
                weights: Vec::new(),
            },
            skin: None,
            texture: None,
            base_color_factor: None,
            metallic_roughness: Some(MetallicRoughness {
                texture: None,
                metallic_factor: 0.5,
                roughness_factor: 0.25,
            }),
            normal_texture: None,
            occlusion_texture: None,
            emissive_texture: None,
            emissive_factor: [0.0, 0.0, 0.0],
            external_images,
            animations: Vec::new(),
            nodes: Vec::new(),
            mesh_node: None,
        }
    }

    /// The pixels of a texture.
    fn texels(texture: &Texture) -> Vec<u8> {
        texture.pixels.clone()
    }

    // Every texturable material slot can name its image as a uri, and the
    // install puts each fetched file in the slot it names - the normal map
    // keeps its scale and the occlusion map its strength, which are material
    // fields read at parse time and carried by the pending entry.
    //
    // MUT:external-install-slot-swapped - installing the base colour into the
    // emissive slot (or any other swap) reds the slot assertions;
    // MUT:external-install-scale-dropped - rebuilding the normal slot with
    // glTF's 1.0 default reds the scale assertion;
    // MUT:external-install-count-unchecked - zipping a short list instead of
    // refusing reds the count assertion.
    #[test]
    fn install_external_images_fills_each_slot_it_names() {
        let png = |texel: [u8; 4]| png_of(2, 2, 0, move |_, _| texel);
        let entry = |image: usize, uri: &str, slot: ImageSlot| ExternalImage {
            image,
            uri: uri.to_owned(),
            slot,
            sampler: Sampler::default(),
            mime: None,
        };
        let mut model = bare_model(vec![
            entry(0, "base.png", ImageSlot::BaseColor),
            entry(1, "mr.png", ImageSlot::MetallicRoughness),
            entry(2, "normal.png", ImageSlot::Normal { scale: 0.5 }),
            entry(3, "occlusion.png", ImageSlot::Occlusion { strength: 0.75 }),
            entry(4, "emissive.png", ImageSlot::Emissive),
        ]);
        let fetched = [
            png([255, 0, 0, 255]),
            png([0, 255, 0, 255]),
            png([0, 0, 255, 255]),
            png([9, 8, 7, 255]),
            png([6, 5, 4, 255]),
        ];
        install_external_images(&mut model, &fetched).unwrap();
        assert_eq!(
            texels(model.texture.as_ref().expect("the base colour slot")),
            [255, 0, 0, 255].repeat(4),
            "base colour"
        );
        assert_eq!(
            texels(
                model
                    .metallic_roughness
                    .as_ref()
                    .expect("the pair exists")
                    .texture
                    .as_ref()
                    .expect("the metallic-roughness slot")
            ),
            [0, 255, 0, 255].repeat(4),
            "metallic-roughness"
        );
        assert_eq!(
            texels(
                &model
                    .normal_texture
                    .as_ref()
                    .expect("the normal slot")
                    .texture
            ),
            [0, 0, 255, 255].repeat(4),
            "normal"
        );
        assert_eq!(
            model
                .normal_texture
                .as_ref()
                .expect("the normal slot")
                .scale,
            0.5,
            "the normal scale survives"
        );
        assert_eq!(
            texels(
                &model
                    .occlusion_texture
                    .as_ref()
                    .expect("the occlusion slot")
                    .texture
            ),
            [9, 8, 7, 255].repeat(4),
            "occlusion"
        );
        assert_eq!(
            model
                .occlusion_texture
                .as_ref()
                .expect("the occlusion slot")
                .strength,
            0.75,
            "the occlusion strength survives"
        );
        assert_eq!(
            texels(model.emissive_texture.as_ref().expect("the emissive slot")),
            [6, 5, 4, 255].repeat(4),
            "emissive"
        );
        let pair = model.metallic_roughness.as_ref().expect("the pair exists");
        assert_eq!(
            (pair.metallic_factor, pair.roughness_factor),
            (0.5, 0.25),
            "the factors belong to the material, not the image"
        );
        // A list that does not cover every entry is refused, not half
        // installed: a slot left empty would draw its 1x1 fallback silently.
        let mut short = model.clone();
        short.texture = None;
        assert_eq!(
            install_external_images(&mut short, &fetched[..4]).unwrap_err(),
            GlbError::ExternalImageCount(5, 4)
        );
        assert!(short.texture.is_none(), "the refusal installed nothing");
        assert_eq!(
            install_external_images(&mut short, &[]).unwrap_err(),
            GlbError::ExternalImageCount(5, 0)
        );
    }

    // An external image with no declared mimeType is decided by its bytes; the
    // JPEG SOI sniffs as a JPEG, the PNG signature as a PNG, the RIFF/WEBP
    // wrapper as a WebP and an ISO-BMFF `ftyp` box with an `avif`/`avis`
    // major brand as an AVIF, and anything else is refused by name rather than
    // handed to a decoder that would say something less clear. A declared type
    // is honoured: a PNG declared image/jpeg fails in the JPEG decoder instead
    // of being sniffed back. Declared image/webp and image/avif are carried to
    // the decode like PNG and JPEG; declared image/ktx2 is the KTX2 refusal, at
    // parse time.
    //
    // MUT:external-bytes-not-sniffed - refusing every undeclared mimeType reds
    // the JPEG case; MUT:external-webp-not-sniffed - dropping the RIFF/WEBP
    // arm answers ExternalImageFormat for the WebP bytes;
    // MUT:external-avif-not-sniffed - dropping the AVIF arm answers
    // ExternalImageFormat for the AVIF bytes and for the header-only file;
    // MUT:external-declared-mime-ignored - sniffing over a declared type
    // decodes the PNG and reds the Jpeg refusal.
    #[test]
    fn an_external_images_format_comes_from_its_bytes_when_undeclared() {
        let undeclared = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.jpg".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        let mut jpeg_model = undeclared.clone();
        install_external_images(&mut jpeg_model, &[JPEG_4X4.to_vec()]).unwrap();
        let texture = jpeg_model.texture.expect("the JPEG is installed");
        assert_eq!(
            (texture.width, texture.height),
            (4, 4),
            "the JPEG's own size"
        );
        // The RIFF/WEBP wrapper sniffs as a WebP and decodes to its quadrants.
        let mut webp_model = undeclared.clone();
        install_external_images(&mut webp_model, &[WEBP_4X4.to_vec()]).unwrap();
        let texture = webp_model.texture.expect("the WebP is installed");
        assert_eq!((texture.width, texture.height), (4, 4));
        assert_eq!(
            &texture.pixels[..8],
            &[255, 0, 0, 255, 255, 0, 0, 255],
            "the top-left quadrant is red, opaque"
        );
        // The ISO-BMFF `ftyp` box sniffs as an AVIF and decodes to the
        // fixture's 64x64 picture.
        let mut avif_model = undeclared.clone();
        install_external_images(&mut avif_model, &[fixture_avif()]).unwrap();
        let texture = avif_model.texture.expect("the AVIF is installed");
        assert_eq!((texture.width, texture.height), (64, 64));
        assert_eq!(texel(&texture.pixels, 64, 0, 0), [136, 27, 255, 255]);
        // Bytes that are none of the four are refused, naming the file.
        let mut model = undeclared.clone();
        let error = install_external_images(&mut model, &[b"not an image".to_vec()]).unwrap_err();
        assert_eq!(error, GlbError::ExternalImageFormat(0, "albedo.jpg".into()));
        assert_eq!(
            error.to_string(),
            r#"image 0 names "albedo.jpg"; the fetched bytes are neither a PNG, a JPEG, a WebP nor an AVIF"#
        );
        // A file that sniffs as an AVIF but does not decode is refused under
        // the AVIF decoder, not as an unknown format: the sniff found the
        // format, the bytes did not honour it.
        let mut header_only = [0u8; 20];
        header_only[0..4].copy_from_slice(&20u32.to_be_bytes());
        header_only[4..8].copy_from_slice(b"ftyp");
        header_only[8..12].copy_from_slice(b"avif");
        let mut model = undeclared.clone();
        let error = install_external_images(&mut model, &[header_only.to_vec()]).unwrap_err();
        assert!(matches!(error, GlbError::Avif(0, _)), "{error:?}");
        // Bytes that start with the KTX2 identifier are refused as KTX2, not
        // as an unknown format: the reason is the missing transcoder.
        let mut ktx2_model = undeclared;
        assert_eq!(
            install_external_images(&mut ktx2_model, &[KTX2_IDENTIFIER.to_vec()]).unwrap_err(),
            GlbError::Ktx2NeedsTranscode(0)
        );
        // A declared mimeType wins over the bytes: a PNG declared JPEG goes to
        // the JPEG decoder and fails there.
        let declared = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.jpg".to_string()),
            mime: "image/jpeg",
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(declared.external_images[0].mime, Some("image/jpeg"));
        let mut declared_model = declared;
        let png = png_of(2, 2, 0, |_, _| [255, 0, 0, 255]);
        let error = install_external_images(&mut declared_model, &[png]).unwrap_err();
        assert!(matches!(error, GlbError::Jpeg(0, _)), "{error:?}");
        // A declared image/webp is carried to the decode, like PNG and JPEG.
        let declared_webp = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.webp".to_string()),
            mime: "image/webp",
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(declared_webp.external_images[0].mime, Some("image/webp"));
        let mut declared_webp_model = declared_webp;
        install_external_images(&mut declared_webp_model, &[WEBP_4X4.to_vec()]).unwrap();
        assert_eq!(
            (
                declared_webp_model.texture.as_ref().unwrap().width,
                declared_webp_model.texture.as_ref().unwrap().height,
            ),
            (4, 4),
        );
        // A declared image/avif is carried the same way and decodes.
        let declared_avif = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.avif".to_string()),
            mime: "image/avif",
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(declared_avif.external_images[0].mime, Some("image/avif"));
        let mut declared_avif_model = declared_avif;
        install_external_images(&mut declared_avif_model, &[fixture_avif()]).unwrap();
        assert_eq!(
            (
                declared_avif_model.texture.as_ref().unwrap().width,
                declared_avif_model.texture.as_ref().unwrap().height,
            ),
            (64, 64),
        );
        // An unsupported declared mimeType is refused at parse time, before any
        // fetch: the bytes could not change the answer.
        let spec = TexSpec {
            uri: Some("albedo.gif".to_string()),
            mime: "image/gif",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::UnsupportedMime(0, "image/gif".into())
        );
        // A model with no external image installs an empty list as a no-op.
        let mut plain = read_glb(&tex_glb(&TexSpec::default())).unwrap();
        install_external_images(&mut plain, &[]).unwrap();
        assert!(plain.texture.is_some());
    }

    // PNG, JPEG, WebP and AVIF are decoded; any other mimeType is refused by
    // name, before its bytes are read. An image with no mimeType says so as the
    // empty string, and `image/ktx2` has its own refusal
    // (`Ktx2NeedsTranscode`, the test below).
    //
    // MUT:unsupported-mime-read-as-png - mapping another mimeType to
    // `image/png` before the decode reds both cases: the fixture's bytes are a
    // PNG, so the reader would decode what it should have refused. (The match's
    // own `_` arm refuses too, but the check above is the one that answers
    // before the image bytes are read.)
    #[test]
    fn a_mime_type_this_reader_does_not_decode_is_refused_by_name() {
        for mime in ["image/gif", ""] {
            let spec = TexSpec {
                mime,
                ..TexSpec::default()
            };
            assert_eq!(
                read_glb(&tex_glb(&spec)).unwrap_err(),
                GlbError::UnsupportedMime(0, mime.to_owned()),
                "{mime:?}"
            );
        }
    }

    /// A `data:` URI holding `bytes` under `mime`, base64 with padding — the
    /// shape an exporter writes and the form the reader decodes.
    fn data_uri(mime: &str, bytes: &[u8]) -> String {
        format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        )
    }

    /// The engine demands canonical padding: a payload with the padding
    /// stripped is refused by name, not silently accepted (the PR's honest
    /// boundary; the mut seat measured an indifferent engine surviving).
    ///
    /// MUT:data-uri-padding-indifferent — switching to an indifferent engine
    /// reds the refusal assertion.
    #[test]
    fn a_data_uri_without_canonical_padding_is_refused_by_name() {
        use base64::engine::general_purpose::STANDARD;
        let unpadded = STANDARD.encode(WEBP_4X4);
        let unpadded = unpadded.trim_end_matches('=');
        let spec = TexSpec {
            images: vec![WEBP_4X4.to_vec()],
            uri: Some(format!("data:image/png;base64,{unpadded}")),
            uri_mime: false,
            ..TexSpec::default()
        };
        let problem = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(
            matches!(problem, GlbError::ExternalUriDataBase64(_, _)),
            "a payload without canonical padding is refused by name: {problem}"
        );
    }

    /// A repeated `;base64` flag is idempotent: the payload decodes exactly
    /// once (the mut seat measured double-decoding surviving the suite).
    ///
    /// MUT:data-uri-double-flag-double-decodes — treating the second flag as
    /// another layer reds the decoded-pixels assertion.
    #[test]
    fn a_repeated_base64_flag_decodes_the_payload_once() {
        use base64::engine::general_purpose::STANDARD;
        let spec = TexSpec {
            images: vec![png_of(2, 2, 0, |_, _| [1, 2, 3, 255])],
            uri: Some(format!(
                "data:image/png;base64;base64,{}",
                STANDARD.encode(png_of(2, 2, 0, |_, _| [1, 2, 3, 255]))
            )),
            uri_mime: false,
            ..TexSpec::default()
        };
        let model = read_glb(&tex_glb(&spec)).unwrap();
        let texture = model.texture.expect("the double flag decodes once");
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(&texture.pixels[..8], &[1, 2, 3, 255, 1, 2, 3, 255]);
    }

    // A `data:` URI's payload is base64 and reaches the same four decoders an
    // embedded image does: the slot is filled while the glb is parsed, so
    // nothing is recorded for the fetch chain and no request follows. The
    // declared type picks the decoder and the pixels prove the payload (not its
    // header) is what was decoded.
    //
    // MUT:data-uri-not-decoded — leaving the slot empty (or recording an
    // external entry) reds every assertion here; MUT:data-uri-payload-dropped —
    // passing the base64 text rather than the decoded bytes to a decoder reds
    // every format; MUT:data-uri-decoders-shared — mapping every type to PNG
    // reds the JPEG, WebP and AVIF cases; MUT:data-uri-avif-mime-unmapped —
    // dropping the `image/avif` arm from `data_uri_mime` answers
    // UnsupportedMime; MUT:data-uri-avif-sniff-dropped — dropping the AVIF arm
    // from `sniff_image` answers ExternalUriDataFormat for the undeclared case.
    #[test]
    fn a_data_uri_with_a_base64_payload_decodes_every_image_format() {
        let png = png_of(2, 2, 0, |x, y| {
            if x == y {
                [255, 0, 0, 255]
            } else {
                [0, 0, 255, 255]
            }
        });
        let png_model = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/png", &png)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        assert!(png_model.external_images.is_empty(), "nothing to fetch");
        let texture = png_model.texture.expect("the data URI's image");
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(
            texture.pixels,
            vec![
                255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255, 255, 0, 0, 255
            ]
        );
        let jpeg = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/jpeg", JPEG_4X4)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap()
        .texture
        .expect("the JPEG data URI");
        assert_eq!((jpeg.width, jpeg.height), (4, 4));
        assert_eq!(jpeg.pixels.len(), 4 * 4 * 4);
        let webp = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/webp", WEBP_4X4)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap()
        .texture
        .expect("the WebP data URI");
        assert_eq!((webp.width, webp.height), (4, 4));
        assert_eq!(&webp.pixels[..8], &[255, 0, 0, 255, 255, 0, 0, 255]);
        let avif_bytes = fixture_avif();
        let avif_pixels = read_glb(include_bytes!("../scenes/texture-avif.glb"))
            .unwrap()
            .texture
            .expect("the fixture's AVIF")
            .pixels;
        let avif = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/avif", &avif_bytes)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap()
        .texture
        .expect("the AVIF data URI");
        assert_eq!((avif.width, avif.height), (64, 64));
        assert_eq!(avif.pixels, avif_pixels, "the same file, the same pixels");
        // No media type and no image mimeType: the `ftyp` brand is sniffed,
        // and the same file decodes to the same pixels.
        let sniffed_avif = read_glb(&tex_glb(&TexSpec {
            uri: Some(format!("data:;base64,{}", STANDARD.encode(&avif_bytes))),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap()
        .texture
        .expect("the sniffed AVIF data URI");
        assert_eq!(sniffed_avif.pixels, avif_pixels);
        // The URI's declaration is honoured over its bytes: PNG bytes under
        // image/avif fail in the AVIF decoder, not in a sniffed PNG.
        let problem = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/avif", &png)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap_err();
        assert!(matches!(problem, GlbError::Avif(0, _)), "{problem:?}");
        // No type in the URI and none in the image: the decoded bytes are
        // sniffed, the order a fetched file with no declared type follows.
        let sniffed = read_glb(&tex_glb(&TexSpec {
            uri: Some(format!("data:;base64,{}", STANDARD.encode(WEBP_4X4))),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap()
        .texture
        .expect("the sniffed data URI");
        assert_eq!((sniffed.width, sniffed.height), (4, 4));
    }

    // The committed fixture is the checker `texture.glb` draws, but its image
    // is a `data:` URI in the glb's JSON rather than bytes in the BIN chunk.
    // Reading the file proves the whole path — parse, base64, decode, slot —
    // with nothing queued for the fetch chain.
    //
    // MUT:data-uri-fixture-mime — writing the URI's mediatype as image/jpeg in
    // make_glb.py reds the decode; MUT:data-uri-fixture-not-base64 — writing a
    // URL-encoded payload reds the read with ExternalUriDataEncoding.
    #[test]
    fn the_committed_data_uri_fixture_draws_its_checker() {
        let model = read_glb(include_bytes!("../scenes/texture-data-uri.glb")).unwrap();
        assert!(
            model.external_images.is_empty(),
            "a data URI is decoded while the glb is read, not fetched"
        );
        let texture = model.texture.expect("the data URI's image");
        assert_eq!((texture.width, texture.height), (8, 8));
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (x + y * 8) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..8 {
            for x in 0..8 {
                let expected = if ((x / 2) + (y / 2)) % 2 == 0 {
                    [255, 0, 0, 255]
                } else {
                    [0, 0, 255, 255]
                };
                assert_eq!(texel(x, y), expected, "texel ({x}, {y})");
            }
        }
    }

    // The data URI's own media type wins over the image's `mimeType`; when the
    // URI writes none, the image's declaration decides; when neither is
    // written, the bytes are sniffed. A declaration is honoured rather than
    // sniffed over, so a URI that lies about its bytes fails in the decoder it
    // named — the rule a fetched file's declared type follows.
    //
    // MUT:data-uri-mime-ignored — decoding by the image's type instead of the
    // URI's reds the first case; MUT:data-uri-mime-not-honoured — sniffing over
    // a declared type reds the two Jpeg refusals; MUT:data-uri-fallback-dropped
    // — ignoring `images[].mimeType` when the URI has no type reds the second
    // Jpeg refusal.
    #[test]
    fn a_data_uris_type_comes_from_its_uri_then_the_image_then_the_bytes() {
        let png = png_of(2, 2, 0, |_, _| [255, 0, 0, 255]);
        // The URI says PNG and the image says JPEG: the URI's type wins and
        // the PNG decodes.
        let model = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/png", &png)),
            mime: "image/jpeg",
            uri_mime: true,
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(
            model.texture.expect("the URI's PNG").pixels,
            [255, 0, 0, 255].repeat(4)
        );
        // The URI says JPEG over PNG bytes: the declaration is honoured, so the
        // failure is the JPEG decoder's and not a sniffed PNG.
        let error = read_glb(&tex_glb(&TexSpec {
            uri: Some(data_uri("image/jpeg", &png)),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap_err();
        assert!(matches!(error, GlbError::Jpeg(0, _)), "{error:?}");
        // The URI writes no type, so the image's mimeType decides — again the
        // declaration is honoured and the JPEG decoder reports the mismatch.
        let error = read_glb(&tex_glb(&TexSpec {
            uri: Some(format!("data:;base64,{}", STANDARD.encode(&png))),
            mime: "image/jpeg",
            uri_mime: true,
            ..TexSpec::default()
        }))
        .unwrap_err();
        assert!(matches!(error, GlbError::Jpeg(0, _)), "{error:?}");
        // Neither declares a type: the bytes are sniffed, and a JPEG is read by
        // the JPEG decoder without any declaration.
        let sniffed = read_glb(&tex_glb(&TexSpec {
            uri: Some(format!("data:;base64,{}", STANDARD.encode(JPEG_4X4))),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(sniffed.texture.expect("the sniffed JPEG").width, 4);
    }

    // Every data URI form this reader cannot read is refused by name: a body
    // with no comma, a URL-encoded (non-base64) payload, a payload that is not
    // valid base64, a declared type this reader does not carry (KTX2 keeps its
    // own refusal; AVIF is decoded, the test above), and a payload that is none
    // of the four formats when no type is declared.
    //
    // MUT:data-uri-encoding-accepted — treating `;base64` as optional reds the
    // encoding cases; MUT:data-uri-base64-unchecked — returning the raw payload
    // text reds the bad-base64 case; MUT:data-uri-format-unmapped — calling an
    // unknown payload PNG reds the format case; MUT:data-uri-ktx2-not-named —
    // answering ExternalUriDataFormat for KTX2 bytes reds the KTX2 case.
    #[test]
    fn a_data_uri_this_reader_cannot_read_is_refused_by_name() {
        let spec = |uri: String| TexSpec {
            uri: Some(uri),
            uri_mime: false,
            ..TexSpec::default()
        };
        // No comma: the body is not `<mediatype>[;base64],<payload>`.
        assert_eq!(
            read_glb(&tex_glb(&spec("data:image/png;base64".to_string()))).unwrap_err(),
            GlbError::ExternalUriData(0)
        );
        // A URL-encoded payload, with or without a media type.
        for uri in [
            "data:image/png,hello%20world",
            "data:,a%2Fb",
            "data:text/plain;charset=utf-8,abc",
        ] {
            assert_eq!(
                read_glb(&tex_glb(&spec(uri.to_string()))).unwrap_err(),
                GlbError::ExternalUriDataEncoding(0),
                "{uri}"
            );
        }
        // A declared base64 payload that is not base64.
        for payload in ["!!!!", "A", "AAAAA"] {
            let uri = format!("data:image/png;base64,{payload}");
            let error = read_glb(&tex_glb(&spec(uri.clone()))).unwrap_err();
            assert!(
                matches!(error, GlbError::ExternalUriDataBase64(0, _)),
                "{uri}: {error:?}"
            );
        }
        // A type this reader does not decode, refused before the payload is
        // looked at; KTX2 keeps its own refusal and its own message.
        for (mime, expected) in [
            (
                "text/plain",
                GlbError::UnsupportedMime(0, "text/plain".to_string()),
            ),
            ("image/ktx2", GlbError::Ktx2NeedsTranscode(0)),
        ] {
            let uri = data_uri(mime, b"payload");
            assert_eq!(
                read_glb(&tex_glb(&spec(uri))).unwrap_err(),
                expected,
                "{mime}"
            );
        }
        // No type anywhere: unknown bytes are a format refusal, and the KTX2
        // identifier is still refused as KTX2 before that.
        let unknown = format!("data:;base64,{}", STANDARD.encode(b"not an image"));
        assert_eq!(
            read_glb(&tex_glb(&spec(unknown))).unwrap_err(),
            GlbError::ExternalUriDataFormat(0)
        );
        let ktx2 = format!("data:;base64,{}", STANDARD.encode(KTX2_IDENTIFIER));
        assert_eq!(
            read_glb(&tex_glb(&spec(ktx2))).unwrap_err(),
            GlbError::Ktx2NeedsTranscode(0)
        );
    }

    // A data URI is not a path: the path rules (a `..` segment, a leading
    // slash, a non-data scheme) do not run on it, and path-shaped text inside
    // its metadata changes nothing. The scheme is read case-insensitively, as a
    // URL scheme is.
    //
    // MUT:data-uri-path-checked — running `check_external_uri` before the data
    // branch reds both URIs (the path check sees a scheme and refuses).
    #[test]
    fn a_data_uri_is_not_a_path() {
        let png = png_of(2, 2, 0, |_, _| [1, 2, 3, 255]);
        let mut uri = String::from("data:image/png;name=../../secret;base64,");
        uri.push_str(&STANDARD.encode(&png));
        let model = read_glb(&tex_glb(&TexSpec {
            uri: Some(uri),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(
            model.texture.expect("the data URI is not a path").pixels,
            [1, 2, 3, 255].repeat(4)
        );
        // The scheme is ASCII case-insensitive.
        let upper = data_uri("image/png", &png).replace("data:", "DATA:");
        assert!(
            read_glb(&tex_glb(&TexSpec {
                uri: Some(upper),
                uri_mime: false,
                ..TexSpec::default()
            }))
            .is_ok()
        );
    }

    // The KTX2 identifier: `«KTX 20»\r\n\x1a\n`, twelve bytes. A test constant
    // rather than one the reader exports: the tests below say what a file that
    // starts with it is refused as.
    const KTX2_IDENTIFIER: &[u8] = &[
        0xab, 0x4b, 0x54, 0x58, 0x20, 0x32, 0x30, 0xbb, 0x0d, 0x0a, 0x1a, 0x0a,
    ];

    /// The committed AVIF fixture's own image bytes, pulled out of the glb they
    /// sit in: the tests and the fixture cannot then carry two different copies.
    /// The bytes are `avif-rust` 0.3.0's upstream
    /// `tests/lossless-sub8x8-palette.avif` (MIT), a 64x64 lossless image.
    fn fixture_avif() -> Vec<u8> {
        let glb = include_bytes!("../scenes/texture-avif.glb");
        let (json, bin) = chunks(glb).expect("the fixture is a glb");
        let image = json
            .get("images")
            .and_then(|images| images.at(0))
            .expect("the fixture's first image");
        assert!(
            matches!(image.get("mimeType"), Some(Json::String(mime)) if mime == "image/avif"),
            "images[0] is the AVIF the extension names",
        );
        let view = image
            .get("bufferView")
            .and_then(Json::as_usize)
            .expect("the AVIF is embedded");
        image_bytes(&json, bin, 0, view)
            .expect("the AVIF's bytes")
            .to_vec()
    }

    /// One RGBA8 texel of an image `side` pixels wide.
    fn texel(pixels: &[u8], side: usize, x: usize, y: usize) -> [u8; 4] {
        let at = (y * side + x) * 4;
        let mut out = [0; 4];
        out.copy_from_slice(&pixels[at..at + 4]);
        out
    }

    /// The same AVIF with the ISO-BMFF `ispe` (spatial extents) box rewritten:
    /// the extent the container declares, before any AV1 decoder runs.
    fn avif_with_extents(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = fixture_avif();
        let at = bytes
            .windows(4)
            .position(|window| window == b"ispe")
            .expect("the fixture has an ispe box");
        bytes[at + 8..at + 12].copy_from_slice(&width.to_be_bytes());
        bytes[at + 12..at + 16].copy_from_slice(&height.to_be_bytes());
        bytes
    }

    /// A `tex_glb` whose `textures` array is written as `textures` — the one
    /// part of the document a test about `extensions` has to replace whole,
    /// and too long for the single-substring `texture_json`.
    fn tex_glb_with_textures(spec: &TexSpec, textures: &str) -> Vec<u8> {
        let bytes = tex_glb(spec);
        let json_length = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
        let json = std::str::from_utf8(&bytes[20..20 + json_length]).unwrap();
        let at = json
            .find(r#""textures":"#)
            .expect("the glb has a textures array");
        let end = at + json[at..].find(']').expect("the array ends") + 1;
        let rewritten = format!("{}\"textures\":{}{}", &json[..at], textures, &json[end..]);
        glb(&rewritten, &bytes[20 + json_length + 8..])
    }

    // The committed WebP fixture: the same quad with a 4x4 lossless WebP
    // embedded under `mimeType: "image/webp"`. The image has no alpha channel,
    // so `image-webp` hands RGB8 and the reader widens it with an opaque alpha;
    // its four 2x2 quadrants are red, green, blue and white, so a reader that
    // reordered rows, swapped channels or dropped the widening cannot pass.
    //
    // MUT:webp-fixture-mime-png — writing `mimeType: "image/png"` in
    // tools/make_glb.py (and regenerating the file) reds this with NotPng
    // before a pixel is read; MUT:webp-rgb-not-widened — returning the
    // decoder's RGB8 straight through reds the RGBA length check;
    // MUT:webp-channels-swapped — swapping the R and B bytes reds the red and
    // blue quadrants.
    #[test]
    fn the_webp_texture_fixture_decodes_its_four_by_four_image() {
        let model = read_glb(include_bytes!("../scenes/texture-webp.glb")).unwrap();
        assert!(model.skin.is_none(), "the quad carries no skin");
        assert_eq!(model.mesh.positions.len(), 4);
        assert_eq!(
            model.base_color_factor,
            Some([1.0, 1.0, 1.0, 1.0]),
            "a texture-only material takes glTF's default factor"
        );
        let texture = model.texture.unwrap();
        assert_eq!((texture.width, texture.height), (4, 4));
        assert_eq!(texture.pixels.len(), 4 * 4 * 4);
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 4 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        for y in 0..4 {
            for x in 0..4 {
                let want = match (x < 2, y < 2) {
                    (true, true) => [255, 0, 0, 255],
                    (false, true) => [0, 255, 0, 255],
                    (true, false) => [0, 0, 255, 255],
                    (false, false) => [255, 255, 255, 255],
                };
                assert_eq!(texel(x, y), want, "quadrant at ({x}, {y})");
            }
        }
    }

    // A lossless WebP that DOES carry an alpha channel: `image-webp` hands RGBA8
    // then, and the reader keeps the fourth channel as the bitstream wrote it
    // (a forced opaque alpha would flatten the 128 to 255, and treating the
    // file as the RGB case would read its bytes three at a time). 2x2: red,
    // green, blue and a white at alpha 128.
    //
    // MUT:webp-always-widened — taking the no-alpha branch for every WebP hands
    // the RGBA bytes to the RGB widening loop and reds this;
    // MUT:webp-alpha-flattened — overwriting the fourth byte with 255 in the
    // alpha branch reds the last texel.
    #[test]
    fn a_lossless_webp_with_alpha_keeps_its_alpha() {
        let spec = TexSpec {
            images: vec![WEBP_2X2_ALPHA.to_vec()],
            mime: "image/webp",
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!((texture.width, texture.height), (2, 2));
        assert_eq!(
            texture.pixels,
            vec![
                255, 0, 0, 255, // row 0: red, green
                0, 255, 0, 255, //
                0, 0, 255, 255, // row 1: blue, half-transparent white
                255, 255, 255, 128,
            ],
            "row-major, top-down, the alpha the file wrote"
        );
    }

    // A WebP this reader cannot decode is refused by name: a side past
    // MAX_TEXTURE from the VP8L header, before the pixel buffer is allocated;
    // a file that is not a WebP, or is truncated, inside the decoder's own
    // error under the WebP variant; and an animation, because a glTF image is
    // one still picture (drawing the first frame would be a silent partial
    // read).
    //
    // MUT:webp-size-unchecked — dropping the MAX_TEXTURE pre-check lets the
    // decoder fail on the bitstream instead, which reds the TooLargeImage
    // assertion; MUT:webp-decode-mapped-to-png — mapping the decoder's error to
    // `GlbError::Png` reds the `Webp` variant assertions;
    // MUT:webp-animation-drawn — dropping the animation check decodes the first
    // frame and reds the animation refusal. This test reads the error only;
    // the order of those refusals against the allocation is pinned beside it by
    // `a_webp_refusal_happens_before_the_pixel_buffer_is_allocated`.
    #[test]
    fn a_webp_this_reader_cannot_decode_is_refused_by_name() {
        // The VP8L header: fourteen bits of width-1, then fourteen of height-1.
        let mut large = WEBP_4X4.to_vec();
        let head = MAX_TEXTURE | (3 << 14);
        large[21..25].copy_from_slice(&head.to_le_bytes());
        let spec = TexSpec {
            images: vec![large],
            mime: "image/webp",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TooLargeImage(0, MAX_TEXTURE + 1, 4, MAX_TEXTURE)
        );
        // A PNG wearing image/webp: the decoder's own error, under our name.
        let spec = TexSpec {
            images: vec![png_of(2, 2, 0, |_, _| [255, 0, 0, 255])],
            mime: "image/webp",
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(error, GlbError::Webp(0, _)), "{error:?}");
        assert!(
            error
                .to_string()
                .starts_with("image 0's WebP does not decode:"),
            "{error}"
        );
        // Truncated after the headers: the decoder fails reading the bitstream.
        let mut truncated = WEBP_4X4.to_vec();
        truncated.truncate(30);
        let spec = TexSpec {
            images: vec![truncated],
            mime: "image/webp",
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(error, GlbError::Webp(0, _)), "{error:?}");
        // An animation is refused by name: a texture is one still image.
        let spec = TexSpec {
            images: vec![WEBP_ANIMATED.to_vec()],
            mime: "image/webp",
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert_eq!(
            error,
            GlbError::Webp(
                0,
                "the file is an animation (2 frames); a texture is one still image".into()
            )
        );
        assert!(error.to_string().contains("one still image"), "{error}");
    }

    // The MAX_TEXTURE budget and the animation refusal run BEFORE the pixel
    // buffer is allocated. That order is invisible to a test that only compares
    // the error: the B03b mutation hoisted `vec![0u8; size]` above the budget
    // check and stayed green because the same TooLargeImage came back. The
    // seam `decode_webp_rgba8_with` takes the allocator, so the recording
    // closure sees whether a byte was asked for and at what size — while the
    // error, the size check and the pixels a file that fits produces are the
    // same as `decode_webp_rgba8`'s (production passes `vec![0u8; size]`).
    //
    // MUT:webp-allocate-before-check — moving `allocate(size)` above the
    // MAX_TEXTURE comparison records 12300 for the 1025x4 file and reds the
    // empty-record assertion (the error is still TooLargeImage);
    // MUT:webp-allocate-before-animation — moving it above the animation
    // refusal records the 2x2 animation's 12 bytes and reds the same
    // assertion; MUT:webp-allocated-size-wrong — calling `allocate(0)` reds
    // the 4x4 unwrap (image-webp refuses the short buffer) before the `[48]`
    // record is even compared.
    #[test]
    fn a_webp_refusal_happens_before_the_pixel_buffer_is_allocated() {
        // A fresh recording closure per call: one closure held across the test
        // keeps `recorded` mutably borrowed, and the assertions could not look
        // at it between calls.
        fn decode(
            bytes: &[u8],
            recorded: &mut Vec<usize>,
        ) -> Result<(u32, u32, Vec<u8>), GlbError> {
            decode_webp_rgba8_with(0, bytes, |size| {
                recorded.push(size);
                vec![0u8; size]
            })
        }

        let mut recorded = Vec::new();
        // Width past the budget (the VP8L header: fourteen bits of width-1,
        // then fourteen of height-1).
        let mut wide = WEBP_4X4.to_vec();
        let head = MAX_TEXTURE | (3 << 14);
        wide[21..25].copy_from_slice(&head.to_le_bytes());
        assert_eq!(
            decode(&wide, &mut recorded).unwrap_err(),
            GlbError::TooLargeImage(0, MAX_TEXTURE + 1, 4, MAX_TEXTURE)
        );
        assert!(
            recorded.is_empty(),
            "the budget is checked before a byte is allocated: {recorded:?}"
        );
        // Height past the budget, so the `||` cannot narrow to the width test.
        let mut tall = WEBP_4X4.to_vec();
        let head = 3 | (MAX_TEXTURE << 14);
        tall[21..25].copy_from_slice(&head.to_le_bytes());
        assert_eq!(
            decode(&tall, &mut recorded).unwrap_err(),
            GlbError::TooLargeImage(0, 4, MAX_TEXTURE + 1, MAX_TEXTURE)
        );
        assert!(
            recorded.is_empty(),
            "the height is checked before a byte is allocated: {recorded:?}"
        );
        // An animation within the budget is refused before allocating too.
        let error = decode(WEBP_ANIMATED, &mut recorded).unwrap_err();
        assert_eq!(
            error,
            GlbError::Webp(
                0,
                "the file is an animation (2 frames); a texture is one still image".into()
            )
        );
        assert!(
            recorded.is_empty(),
            "the animation is refused before a byte is allocated: {recorded:?}"
        );
        // A file that fits asks the allocator once, for exactly the size the
        // decoder said it would write: the 4x4 lossless WebP has no alpha, so
        // RGB8 = 48 bytes (the widening to RGBA8 happens in its own buffer).
        let (width, height, pixels) = decode(WEBP_4X4, &mut recorded).unwrap();
        assert_eq!((width, height), (4, 4));
        assert_eq!(recorded, vec![48]);
        assert_eq!(pixels.len(), 4 * 4 * 4);
    }

    // `EXT_texture_webp`: the extension's `source` is the image the texture
    // draws, whether or not the base `source` names another one. The base
    // source here names a PNG of a colour no quadrant of the WebP is, so a
    // reader that ignored `extensions` draws a different picture; and the case
    // with no base source catches a reader that always decodes images[0].
    //
    // MUT:ext-webp-ignored — dropping the extension arm decodes the fallback
    // PNG and reds the first two cases; MUT:ext-webp-always-image-zero —
    // ignoring the source the extension names passes the first two and reds
    // the "extension names image 1" case; MUT:ext-webp-base-source-first —
    // preferring a written base `source` over the extension reds the
    // both-sources case.

    // The committed `EXT_texture_webp` fixture — not a glb built in memory —
    // names its WebP in the extension and a PNG as the base `source`: the file
    // a page would ship must decode through the same chain the synthetic cases
    // above pin, and the extension's image (the four-colour WebP) must be what
    // the draw samples, not the fallback's single colour.
    //
    // MUT:fixture-ext-webp-unread — pointing the fixture's extension at image 1
    // (the PNG) reds the quadrant assertions; MUT:fixture-ext-webp-fallback —
    // dropping the extension reds them the same way (the base source draws).
    #[test]
    fn the_committed_extension_fixture_draws_the_webp_not_the_fallback() {
        let model = read_glb(include_bytes!("../scenes/texture-webp-ext.glb")).unwrap();
        let texture = model.texture.expect("the material names a texture");
        assert_eq!((texture.width, texture.height), (4, 4), "the WebP is 4x4");
        let texel = |x: usize, y: usize| -> [u8; 4] {
            let at = (y * 4 + x) * 4;
            let mut out = [0u8; 4];
            out.copy_from_slice(&texture.pixels[at..at + 4]);
            out
        };
        assert_eq!(texel(0, 0), [255, 0, 0, 255], "top-left quadrant is red");
        assert_eq!(texel(3, 0), [0, 255, 0, 255], "top-right is green");
        assert_eq!(texel(0, 3), [0, 0, 255, 255], "bottom-left is blue");
        assert_eq!(texel(3, 3), [255, 255, 255, 255], "bottom-right is white");
        assert!(
            !texture
                .pixels
                .as_chunks::<4>()
                .0
                .contains(&[10, 20, 30, 255]),
            "drawing the PNG fallback would put its single colour in every texel"
        );
    }

    #[test]
    fn the_webp_extension_names_the_image_the_texture_draws() {
        let fallback = png_of(2, 2, 0, |_, _| [10, 20, 30, 255]);
        let spec = || TexSpec {
            images: vec![WEBP_4X4.to_vec(), fallback.clone()],
            image_mimes: Some(vec!["image/webp", "image/png"]),
            ..TexSpec::default()
        };
        let assert_webp = |texture: &Texture| {
            assert_eq!((texture.width, texture.height), (4, 4));
            assert_eq!(&texture.pixels[..8], &[255, 0, 0, 255, 255, 0, 0, 255]);
            assert_eq!(&texture.pixels[8..16], &[0, 255, 0, 255, 0, 255, 0, 255]);
        };
        let assert_fallback = |texture: &Texture| {
            assert_eq!((texture.width, texture.height), (2, 2));
            assert_eq!(texture.pixels, [10u8, 20, 30, 255].repeat(4));
        };
        // Both sources written: the extension wins.
        let bytes = tex_glb_with_textures(
            &spec(),
            r#"[{"sampler":0,"source":1,"extensions":{"EXT_texture_webp":{"source":0}}}]"#,
        );
        assert_webp(&read_glb(&bytes).unwrap().texture.unwrap());
        // No base source at all: the extension is the only name.
        let bytes = tex_glb_with_textures(
            &spec(),
            r#"[{"sampler":0,"extensions":{"EXT_texture_webp":{"source":0}}}]"#,
        );
        assert_webp(&read_glb(&bytes).unwrap().texture.unwrap());
        // The extension names image 1 (the PNG) while the base source names
        // the WebP: the extension still decides, so the PNG is drawn.
        let bytes = tex_glb_with_textures(
            &spec(),
            r#"[{"sampler":0,"source":0,"extensions":{"EXT_texture_webp":{"source":1}}}]"#,
        );
        assert_fallback(&read_glb(&bytes).unwrap().texture.unwrap());
        // No extension: the base source is the image.
        let bytes = tex_glb_with_textures(&spec(), r#"[{"sampler":0,"source":1}]"#);
        assert_fallback(&read_glb(&bytes).unwrap().texture.unwrap());
        // Both extensions on one texture: EXT_texture_webp is the one this
        // reader decodes, so it wins regardless of the object's key order
        // (KHR_texture_basisu is written FIRST here).
        let bytes = tex_glb_with_textures(
            &spec(),
            r#"[{"sampler":0,"source":1,"extensions":{"KHR_texture_basisu":{"source":1},"EXT_texture_webp":{"source":0}}}]"#,
        );
        assert_webp(&read_glb(&bytes).unwrap().texture.unwrap());
        // A malformed extension is refused by name, never ignored: a value
        // that is not an object, a source that is not an index, a missing
        // source, and an `extensions` that is not an object.
        for (textures, error) in [
            (
                r#"[{"source":0,"extensions":{"EXT_texture_webp":7}}]"#,
                GlbError::Malformed("EXT_texture_webp"),
            ),
            (
                r#"[{"source":0,"extensions":{"EXT_texture_webp":{"source":"0"}}}]"#,
                GlbError::Malformed("EXT_texture_webp.source"),
            ),
            (
                r#"[{"source":0,"extensions":{"EXT_texture_webp":{}}}]"#,
                GlbError::ImageSource(0),
            ),
            (
                r#"[{"source":0,"extensions":[]}]"#,
                GlbError::Malformed("texture.extensions"),
            ),
        ] {
            let bytes = tex_glb_with_textures(&spec(), textures);
            assert_eq!(read_glb(&bytes).unwrap_err(), error, "{textures}");
        }
    }

    // `KHR_texture_basisu` is refused by name, and the refusal names the image
    // the extension points at — not the base `source` the file also wrote. The
    // committed fixture is exactly that shape: the extension over a PNG this
    // reader can draw, so ignoring `extensions` stays green and says nothing.
    //
    // MUT:basisu-extension-ignored — dropping the KHR arm decodes the PNG and
    // reds every refusal; MUT:basisu-error-names-the-fallback — answering the
    // base source's index (0) instead of the extension's reds the image-1 case;
    // MUT:basisu-skipped-without-base-source — refusing only when a base
    // `source` is written reds the no-source case.
    #[test]
    fn a_basisu_texture_is_refused_by_name() {
        let error = read_glb(include_bytes!("../scenes/texture-ktx2-basisu.glb")).unwrap_err();
        assert_eq!(error, GlbError::BasisUniversalUnsupported(0, 0));
        assert!(error.to_string().contains("KHR_texture_basisu"), "{error}");
        assert!(error.to_string().contains("ETC1S/UASTC"), "{error}");
        assert!(
            error.to_string().contains("PNG, JPEG, WebP or AVIF"),
            "{error}"
        );
        let spec = TexSpec {
            images: vec![
                png_of(2, 2, 0, |_, _| [0, 255, 0, 255]),
                png_of(2, 2, 0, |_, _| [0, 0, 255, 255]),
            ],
            ..TexSpec::default()
        };
        // The refusal names the extension's image (1), not the base source (0).
        let bytes = tex_glb_with_textures(
            &spec,
            r#"[{"sampler":0,"source":0,"extensions":{"KHR_texture_basisu":{"source":1}}}]"#,
        );
        assert_eq!(
            read_glb(&bytes).unwrap_err(),
            GlbError::BasisUniversalUnsupported(0, 1)
        );
        // With no base source at all it is still the extension's refusal.
        let bytes = tex_glb_with_textures(
            &spec,
            r#"[{"sampler":0,"extensions":{"KHR_texture_basisu":{"source":0}}}]"#,
        );
        assert_eq!(
            read_glb(&bytes).unwrap_err(),
            GlbError::BasisUniversalUnsupported(0, 0)
        );
        // Malformed shapes are refused by name too.
        for (textures, error) in [
            (
                r#"[{"source":0,"extensions":{"KHR_texture_basisu":7}}]"#,
                GlbError::Malformed("KHR_texture_basisu"),
            ),
            (
                r#"[{"source":0,"extensions":{"KHR_texture_basisu":{"source":"0"}}}]"#,
                GlbError::Malformed("KHR_texture_basisu.source"),
            ),
            (
                r#"[{"source":0,"extensions":{"KHR_texture_basisu":{}}}]"#,
                GlbError::ImageSource(0),
            ),
        ] {
            let bytes = tex_glb_with_textures(&spec, textures);
            assert_eq!(read_glb(&bytes).unwrap_err(), error, "{textures}");
        }
    }

    // The committed AVIF fixture is a real picture: an `EXT_texture_avif`
    // extension names a 64x64 lossless AVIF (the upstream `avif-rust` fixture)
    // and the base `source` names a green PNG fallback. The extension is
    // followed and the AVIF is decoded, so the fallback is not drawn — a reader
    // that dropped the extension would draw green and nothing else.
    //
    // The texels are pinned from `avif-rust`'s own decode: the decoder is not
    // bit-exact with dav1d (its suite owns that comparison against the FFmpeg
    // oracle), so this test owns "the same bytes tomorrow", not "dav1d's
    // bytes". The corners, the centre and the four 8x8 quadrants carry
    // different palette entries, so a row order or channel swap cannot pass.
    //
    // MUT:avif-extension-dropped — dropping the EXT_texture_avif arm decodes the
    // fallback PNG and reds the texels; MUT:avif-extension-fallback-first —
    // preferring `source` over the extension does the same;
    // MUT:avif-channels-swapped — swapping R and B in the decoded pixels reds
    // the pinned texels.
    #[test]
    fn the_avif_texture_fixture_decodes_its_sixty_four_square_image() {
        let model = read_glb(include_bytes!("../scenes/texture-avif.glb")).unwrap();
        assert!(model.skin.is_none(), "the quad carries no skin");
        assert_eq!(model.mesh.positions.len(), 4);
        assert_eq!(
            model.base_color_factor,
            Some([1.0, 1.0, 1.0, 1.0]),
            "a texture-only material takes glTF's default factor"
        );
        let texture = model.texture.expect("the extension's AVIF is decoded");
        assert_eq!((texture.width, texture.height), (64, 64));
        assert_eq!(texture.pixels.len(), 64 * 64 * 4);
        assert_eq!(texel(&texture.pixels, 64, 0, 0), [136, 27, 255, 255]);
        assert_eq!(texel(&texture.pixels, 64, 63, 0), [0, 231, 255, 255]);
        assert_eq!(texel(&texture.pixels, 64, 0, 63), [255, 24, 0, 255]);
        assert_eq!(texel(&texture.pixels, 64, 63, 63), [0, 231, 255, 255]);
        assert_eq!(texel(&texture.pixels, 64, 8, 8), [65, 46, 0, 255]);
        assert_eq!(texel(&texture.pixels, 64, 16, 16), [29, 55, 0, 255]);
        assert_eq!(texel(&texture.pixels, 64, 31, 31), [23, 52, 18, 255]);
        assert_eq!(texel(&texture.pixels, 64, 32, 32), [0, 3, 66, 255]);
        assert_eq!(texel(&texture.pixels, 64, 40, 40), [0, 74, 194, 255]);
        // The file carries no alpha auxiliary, so every texel is opaque.
        assert!(
            texture
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|texel| texel[3] == 255),
            "an AVIF with no alpha auxiliary decodes as opaque RGBA"
        );
        // The fallback is 2x2 green: neither its size nor its colour arrived.
        assert_ne!(texel(&texture.pixels, 64, 0, 0), [0, 255, 0, 255]);
    }

    /// The decode-time extent check on its own: a grid image has no ispe of
    /// its own, so its size only exists after composition and the container
    /// pre-decode check cannot see it. check_decoded_extent is that second
    /// line, and a single overflowing side has to hit it.
    ///
    /// MUT:avif-decoded-extent-unchecked -- `||` -> `&&` accepts a single
    /// overflowing side and reds these cases; a grid image cannot be built
    /// from a fixture this repo owns, so the seam is called directly.
    #[test]
    fn an_avif_decoded_past_the_budget_is_refused_after_decoding() {
        assert!(check_decoded_extent(0, 64, 64).is_ok());
        assert!(check_decoded_extent(0, MAX_TEXTURE + 1, 64).is_err());
        assert!(check_decoded_extent(0, 64, MAX_TEXTURE + 1).is_err());
    }

    // The AVIF sniff is the ISO-BMFF `ftyp` type at bytes 4..8 plus an `avif`
    // or `avis` major brand at bytes 8..12, and nothing else: a different major
    // brand (a HEIF file's `mif1`, say) is not an AVIF promise, the box type
    // has to be `ftyp`, and a buffer too short to hold the header is refused
    // rather than read past its end.
    //
    // MUT:avif-sniff-brand-dropped — matching only `avif` reds the `avis`
    // case; MUT:avif-sniff-brand-ignored — dropping the brand test reds the
    // `mif1` case; MUT:avif-sniff-box-type-shifted — reading the major brand
    // at 4..8 reds the two short cases; MUT:avif-sniff-short-buffer — dropping
    // the length check panics on the empty slice.
    #[test]
    fn an_avif_is_sniffed_by_its_ftyp_type_and_major_brand() {
        let mut head = [0u8; 16];
        head[4..8].copy_from_slice(b"ftyp");
        head[8..12].copy_from_slice(b"avif");
        assert!(is_avif(&head));
        assert_eq!(sniff_image(&head), Some("image/avif"));
        head[8..12].copy_from_slice(b"avis");
        assert_eq!(sniff_image(&head), Some("image/avif"));
        for brand in [*b"mif1", *b"heic", *b"msf1"] {
            head[8..12].copy_from_slice(&brand);
            assert!(!is_avif(&head), "{brand:?}");
            assert_eq!(sniff_image(&head), None, "{brand:?}");
        }
        head[8..12].copy_from_slice(b"avif");
        head[4..8].copy_from_slice(b"meta");
        assert!(!is_avif(&head), "the box type has to be ftyp");
        // The 12-byte floor: a prefix long enough to hold the box type but not
        // the brand must answer false rather than read past its end. (Eight
        // bytes short-circuits on the box type, so it cannot pin the floor.)
        //
        // MUT:avif-short-header-read -- lowering the floor to 8 reads
        // bytes[8..12] of a 9..11-byte slice and panics here.
        for len in 9..12 {
            head[4..8].copy_from_slice(b"ftyp");
            let prefix = &head[..len];
            assert!(!is_avif(prefix), "{len} bytes are not a header");
        }
        assert!(!is_avif(&head[..8]), "eight bytes are not a header");
        assert!(!is_avif(&[]));
        // The committed fixture's own bytes sniff as AVIF.
        assert_eq!(sniff_image(&fixture_avif()), Some("image/avif"));
    }

    // A plain `image/avif` decoded without any extension, the extension
    // priority (WebP > AVIF > the base `source`), and the refusals that belong
    // to the AVIF path: a container `ispe` past MAX_TEXTURE is refused before
    // the AV1 decoder runs, and bytes that are not an AVIF fail under the AVIF
    // decoder rather than being sniffed into another one.
    //
    // MUT:avif-mime-not-carried — dropping the `image/avif` arm from
    // `image_mime` / `decode_image_bytes` reds the plain case with
    // UnsupportedMime; MUT:avif-ispe-unchecked — dropping the pre-decode extent
    // check lets the decoder answer Avif (its ispe/AV1 mismatch) instead of
    // TooLargeImage; MUT:avif-decode-error-unmapped — passing the bytes through
    // as pixels reds the two refusal cases; MUT:avif-priority-source-first —
    // preferring `source` over the extension reds the plain and priority cases;
    // MUT:avif-before-webp — checking EXT_texture_avif before EXT_texture_webp
    // draws the AVIF where the file asked for the WebP.
    #[test]
    fn an_avif_image_decodes_and_its_own_refusals_stay() {
        let avif = fixture_avif();
        let fixture_pixels = read_glb(include_bytes!("../scenes/texture-avif.glb"))
            .unwrap()
            .texture
            .expect("the fixture's AVIF")
            .pixels;
        // A plain image/avif, no extension: the same file decodes to the same
        // pixels.
        let spec = TexSpec {
            images: vec![avif.clone()],
            mime: "image/avif",
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec))
            .unwrap()
            .texture
            .expect("the plain AVIF");
        assert_eq!((texture.width, texture.height), (64, 64));
        assert_eq!(texture.pixels, fixture_pixels);
        // The extension only names an image: when it names a PNG the PNG is
        // decoded, whatever the base source names.
        let spec = TexSpec {
            images: vec![avif.clone(), png_of(2, 2, 0, |_, _| [0, 255, 0, 255])],
            image_mimes: Some(vec!["image/avif", "image/png"]),
            ..TexSpec::default()
        };
        let bytes = tex_glb_with_textures(
            &spec,
            r#"[{"sampler":0,"source":0,"extensions":{"EXT_texture_avif":{"source":1}}}]"#,
        );
        let texture = read_glb(&bytes).unwrap().texture.unwrap();
        assert_eq!(texture.pixels, [0, 255, 0, 255].repeat(4));
        // Both extensions: EXT_texture_webp is the one this reader answers
        // first, so the AVIF is not the image, whatever the key order.
        let spec = TexSpec {
            images: vec![avif.clone(), WEBP_4X4.to_vec()],
            image_mimes: Some(vec!["image/avif", "image/webp"]),
            ..TexSpec::default()
        };
        let bytes = tex_glb_with_textures(
            &spec,
            r#"[{"sampler":0,"source":0,"extensions":{"EXT_texture_avif":{"source":0},"EXT_texture_webp":{"source":1}}}]"#,
        );
        let texture = read_glb(&bytes).unwrap().texture.unwrap();
        assert_eq!(
            (texture.width, texture.height),
            (4, 4),
            "EXT_texture_webp answers before EXT_texture_avif"
        );
        // Both extensions when the file also carries a basisu texture: the
        // basisu refusal is the one this reader answers, so a file that offers
        // KTX2 first is not silently decoded as AVIF.
        //
        // MUT:avif-before-basisu -- moving the EXT_texture_avif arm above the
        // KHR_texture_basisu arm decodes the AVIF and reds this case.
        let spec = TexSpec {
            images: vec![avif.clone(), b"not a ktx2".to_vec()],
            image_mimes: Some(vec!["image/avif", "image/ktx2"]),
            ..TexSpec::default()
        };
        let bytes = tex_glb_with_textures(
            &spec,
            r#"[{"sampler":0,"source":0,"extensions":{"EXT_texture_avif":{"source":0},"KHR_texture_basisu":{"source":1}}}]"#,
        );
        assert!(
            matches!(
                read_glb(&bytes).unwrap_err(),
                GlbError::BasisUniversalUnsupported(_, _)
            ),
            "KHR_texture_basisu answers before EXT_texture_avif"
        );
        // A side past the budget is refused from the container's own extent,
        // before the AV1 decoder allocates anything.
        let spec = TexSpec {
            images: vec![avif_with_extents(1025, 1025)],
            mime: "image/avif",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TooLargeImage(0, 1025, 1025, MAX_TEXTURE)
        );
        // The declared mime decides, not the bytes: a PNG wearing image/avif
        // fails in the AVIF decoder, and a truncated real file fails the same
        // way. Neither is sniffed into another decoder.
        let spec = TexSpec {
            images: vec![png_of(2, 2, 0, |_, _| [1, 2, 3, 255])],
            mime: "image/avif",
            ..TexSpec::default()
        };
        let problem = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(problem, GlbError::Avif(0, _)), "{problem:?}");
        let mut truncated = avif;
        truncated.truncate(64);
        let spec = TexSpec {
            images: vec![truncated],
            mime: "image/avif",
            ..TexSpec::default()
        };
        let problem = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(problem, GlbError::Avif(0, _)), "{problem:?}");
        // Malformed extension shapes are refused by name.
        let spec = TexSpec {
            images: vec![
                png_of(2, 2, 0, |_, _| [9, 9, 9, 255]),
                png_of(2, 2, 0, |_, _| [8, 8, 8, 255]),
            ],
            ..TexSpec::default()
        };
        for (textures, expected) in [
            (
                r#"[{"source":0,"extensions":{"EXT_texture_avif":7}}]"#,
                GlbError::Malformed("EXT_texture_avif"),
            ),
            (
                r#"[{"source":0,"extensions":{"EXT_texture_avif":{"source":"0"}}}]"#,
                GlbError::Malformed("EXT_texture_avif.source"),
            ),
            (
                r#"[{"source":0,"extensions":{"EXT_texture_avif":{}}}]"#,
                GlbError::ImageSource(0),
            ),
        ] {
            let bytes = tex_glb_with_textures(&spec, textures);
            assert_eq!(read_glb(&bytes).unwrap_err(), expected, "{textures}");
        }
    }
    // A KTX2 image is refused by name wherever a file can say so: the embedded
    // `mimeType`, a `uri` image that declares it (at parse time, before any
    // fetch), and fetched bytes that start with the KTX2 identifier. The
    // mimeType is what answers for an embedded image — a PNG wearing
    // `image/ktx2` is the same refusal — and the committed fixture carries the
    // real twelve-byte identifier under the mime. The refusal says why: a
    // `.ktx2` in glTF is Basis Universal, whose ETC1S/UASTC data needs a
    // transcoder this component does not ship.
    //
    // MUT:ktx2-mime-unmapped — dropping both mime branches answers
    // UnsupportedMime and reds the three mime cases; MUT:ktx2-sniff-dropped —
    // dropping the identifier arm in `decode_external` answers
    // ExternalImageFormat and reds the fetched-bytes case.
    #[test]
    fn a_ktx2_image_is_refused_by_name() {
        let error = read_glb(include_bytes!("../scenes/texture-ktx2.glb")).unwrap_err();
        assert_eq!(error, GlbError::Ktx2NeedsTranscode(0));
        assert!(error.to_string().contains("Basis Universal"), "{error}");
        assert!(error.to_string().contains("ETC1S/UASTC"), "{error}");
        assert!(
            error.to_string().contains("PNG, JPEG, WebP or AVIF"),
            "{error}"
        );
        // The mimeType decides, not the bytes: a PNG wearing image/ktx2.
        let spec = TexSpec {
            mime: "image/ktx2",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::Ktx2NeedsTranscode(0)
        );
        // A uri image that declares image/ktx2 is refused at parse time: the
        // bytes could not change the answer.
        let spec = TexSpec {
            uri: Some("albedo.ktx2".to_string()),
            mime: "image/ktx2",
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::Ktx2NeedsTranscode(0)
        );
        // Fetched bytes that start with the identifier, no declared mime: the
        // bytes decide and they name the reason.
        let mut model = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.ktx2".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(model.external_images[0].mime, None);
        assert_eq!(
            install_external_images(&mut model, &[KTX2_IDENTIFIER.to_vec()]).unwrap_err(),
            GlbError::Ktx2NeedsTranscode(0)
        );
        // The length is pinned: a shorter prefix is not the identifier and falls
        // to the unknown-format refusal instead (the fixture never matches by
        // accident on its first bytes alone).
        let mut model = read_glb(&tex_glb(&TexSpec {
            uri: Some("albedo.ktx2".to_string()),
            uri_mime: false,
            ..TexSpec::default()
        }))
        .unwrap();
        assert_eq!(
            install_external_images(&mut model, &[KTX2_IDENTIFIER[..8].to_vec()]).unwrap_err(),
            GlbError::ExternalImageFormat(0, "albedo.ktx2".into())
        );
    }

    // Adam7 interlacing is not decoded. The interlace byte is read from IHDR
    // here, before minipng is called, so the refusal names the interlace rather
    // than the decoder's own error.
    //
    // MUT:interlace-unchecked - dropping the IHDR interlace test lets minipng
    // answer UnsupportedInterlace inside Png(0, ...) and reds this.
    #[test]
    fn an_interlaced_png_is_refused_by_name() {
        let spec = TexSpec {
            images: vec![png_of(2, 2, 1, |_, _| [255, 0, 0, 255])],
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::Interlaced(0)
        );
    }

    // A side past MAX_TEXTURE is refused from the PNG's header, before the
    // texel buffer is allocated; a side of exactly MAX_TEXTURE is read.
    //
    // MUT:max-texture-unchecked - dropping the size comparison decodes the
    // 1025-wide image and reds the unwrap_err() here.
    // MUT:max-texture-literal - lowering MAX_TEXTURE to 512 keeps the two
    // sides of the comparison consistent and would stay green; the literal
    // assertions below red it.
    #[test]
    fn an_image_larger_than_the_budget_is_refused_by_name() {
        assert_eq!(MAX_TEXTURE, 1024, "the budget's own literal");
        let wide = png_of(MAX_TEXTURE + 1, 1, 0, |_, _| [255, 255, 255, 255]);
        let spec = TexSpec {
            images: vec![wide],
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert_eq!(
            error,
            GlbError::TooLargeImage(0, MAX_TEXTURE + 1, 1, MAX_TEXTURE)
        );
        assert_eq!(
            error.to_string(),
            format!(
                "image 0 is {}x1; this reader decodes at most {MAX_TEXTURE}x{MAX_TEXTURE}",
                MAX_TEXTURE + 1
            )
        );
        assert!(
            error.to_string().contains("at most 1024x1024"),
            "the refusal's message spells the budget literally: {error}"
        );
        let fits = png_of(MAX_TEXTURE, 1, 0, |_, _| [255, 0, 0, 255]);
        let spec = TexSpec {
            images: vec![fits],
            ..TexSpec::default()
        };
        let texture = read_glb(&tex_glb(&spec)).unwrap().texture.unwrap();
        assert_eq!((texture.width, texture.height), (MAX_TEXTURE, 1));
        // The height is checked too, not only the width.
        let tall = png_of(1, MAX_TEXTURE + 1, 0, |_, _| [255, 0, 0, 255]);
        let spec = TexSpec {
            images: vec![tall],
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TooLargeImage(0, 1, MAX_TEXTURE + 1, MAX_TEXTURE)
        );
    }

    // A baseColorTexture with no TEXCOORD_0 cannot be sampled: every vertex
    // would read one texel. The pair is refused together rather than drawn as a
    // flat colour.
    //
    // MUT:texture-without-uv-accepted - dropping the has_uv check reds this.
    #[test]
    fn a_base_color_texture_without_texcoord_is_refused_by_name() {
        let spec = TexSpec {
            uvs: None,
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TextureWithoutUv("baseColorTexture")
        );
        assert!(
            read_glb(&tex_glb(&TexSpec::default()))
                .unwrap()
                .texture
                .is_some(),
            "the same file with TEXCOORD_0 carries its texture"
        );
    }

    // TEXCOORD_0 has one pair a vertex: a shorter array would make the GPU skip
    // the whole draw, and a longer one means the coordinates and positions are
    // not the same vertex stream.
    //
    // MUT:uv-count-unchecked - dropping the length check reds this.
    #[test]
    fn a_texcoord_array_with_fewer_vertices_than_the_mesh_is_refused() {
        let spec = TexSpec {
            uvs: Some((5126, "VEC2", 3)),
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::UvVertexCount(3, 4)
        );
    }

    // The other direction: five pairs for four vertices. A check written as
    // `uvs.len() < positions.len()` would let this file through and bind an
    // attribute array longer than the vertex stream it is drawn with.
    //
    // MUT:uv-longer-array-accepted - `!=` narrowed to `<` accepts five pairs for
    // four vertices and reds the unwrap_err() here.
    #[test]
    fn a_texcoord_array_with_more_vertices_than_the_mesh_is_refused() {
        let spec = TexSpec {
            uvs: Some((5126, "VEC2", 5)),
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::UvVertexCount(5, 4)
        );
    }

    // TEXCOORD_0 is VEC2 FLOAT. A normalised u8 pair would be read as one f32
    // pair by the width table alone (half the vertices), and a VEC3's first
    // eight bytes as a VEC2 - so the declared pair is checked first.
    //
    // MUT:uv-type-unchecked - dropping the declared-pair check reds this.
    #[test]
    fn a_texcoord_accessor_that_is_not_vec2_f32_is_refused_by_name() {
        for (component, kind) in [(5121, "VEC2"), (5126, "VEC3")] {
            let spec = TexSpec {
                uvs: Some((component, kind, 4)),
                ..TexSpec::default()
            };
            assert_eq!(
                read_glb(&tex_glb(&spec)).unwrap_err(),
                GlbError::UnsupportedAccessor(2, format!("TEXCOORD_0 {kind} {component}"))
            );
        }
    }

    // Two different ways an image is not a decodable PNG: bytes that are not a
    // PNG at all (named by signature), and a valid IHDR whose data never comes
    // (named by the decoder's own refusal).
    #[test]
    fn a_png_that_does_not_decode_is_refused_by_name() {
        let spec = TexSpec {
            images: vec![b"not a png at all".to_vec()],
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::NotPng(0, *b"not ")
        );
        let mut truncated = png_of(2, 2, 0, |_, _| [255, 0, 0, 255]);
        truncated.truncate(33); // signature and IHDR, and not one IDAT byte
        let spec = TexSpec {
            images: vec![truncated],
            ..TexSpec::default()
        };
        let error = read_glb(&tex_glb(&spec)).unwrap_err();
        assert!(matches!(error, GlbError::Png(0, _)), "{error:?}");
    }

    // The RGBA8 length self-check. minipng cannot produce a short buffer (its
    // own contract), so the guard is pinned directly: it is what stands between
    // a decoder change and uploading fewer than width*height*4 bytes.
    //
    // MUT:rgba8-length-unchecked - returning the buffer unchecked reds the
    // unwrap_err() here.
    #[test]
    fn the_rgba8_length_self_check_refuses_a_short_buffer() {
        assert_eq!(
            rgba8_len_checked(0, 2, 2, vec![0u8; 15]).unwrap_err(),
            GlbError::ImageLength(0, 15, 2, 2, 16)
        );
        assert_eq!(
            rgba8_len_checked(0, 2, 2, vec![0u8; 15])
                .unwrap_err()
                .to_string(),
            "image 0 decodes to 15 bytes; 2x2 RGBA8 is 16"
        );
        assert_eq!(
            rgba8_len_checked(0, 2, 2, vec![7u8; 16]).unwrap(),
            vec![7u8; 16]
        );
    }

    // A wrap mode or filter this reader does not implement is refused by name
    // rather than passed to GL as whatever the number happened to be. In
    // particular a fractional value is not truncated into a valid constant.
    //
    // MUT:wrap-unknown-accepted - mapping an unknown wrap to Repeat reds the
    // 33648 case; MUT:filter-value-truncated - casting the number to usize reds
    // the 10497.5 case.
    #[test]
    fn a_sampler_value_this_reader_does_not_implement_is_refused_by_name() {
        for (text, expected) in [
            (r#"{"wrapS":33648}"#, GlbError::UnsupportedWrap(0, 33648.0)),
            (r#"{"wrapT":33648}"#, GlbError::UnsupportedWrap(0, 33648.0)),
            (
                r#"{"wrapS":10497.5}"#,
                GlbError::UnsupportedWrap(0, 10497.5),
            ),
            (
                r#"{"magFilter":9987}"#,
                GlbError::UnsupportedFilter(0, "magFilter", 9987.0),
            ),
            (
                r#"{"minFilter":9730}"#,
                GlbError::UnsupportedFilter(0, "minFilter", 9730.0),
            ),
        ] {
            let spec = TexSpec {
                sampler: Some((text.to_owned(), 0)),
                ..TexSpec::default()
            };
            assert_eq!(read_glb(&tex_glb(&spec)).unwrap_err(), expected, "{text}");
        }
    }

    // Every index on the chain that names nothing is refused by name: the
    // material's texture, the texture's source, the texture's sampler.
    #[test]
    fn a_texture_index_that_names_nothing_is_refused_by_name() {
        let spec = TexSpec {
            texture: 1,
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TextureMissing(0, 1)
        );
        let spec = TexSpec {
            source: None,
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::ImageSource(0)
        );
        let spec = TexSpec {
            source: Some(1),
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::ImageMissing(0, 1)
        );
        let spec = TexSpec {
            sampler: Some((r#"{}"#.to_owned(), 1)),
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::SamplerMissing(0, 1)
        );
    }

    // The five branches that have no happy-path counterpart: a material index
    // past the materials list, a baseColorTexture with no index, an image with
    // no bufferView, an image bufferView past the views list, and an image
    // bufferView whose range ends past the BIN chunk. Each names what it could
    // not resolve.
    //
    // MUT:material-missing-accepted — a missing material answered as no texture
    // reds the first assertion. MUT:texture-index-missing-defaulted — a missing
    // index defaulted to 0 reds the second. MUT:image-without-data-defaulted —
    // a missing bufferView defaulted to 0 reds the third.
    // MUT:image-view-missing-defaulted — a missing view replaced by an empty
    // one reds the fourth. MUT:image-buffer-overflow-accepted — an image range
    // past the BIN answered as an empty slice reds the fifth.
    #[test]
    fn the_five_texture_chain_refusals_are_each_named() {
        let error = read_glb(&texture_json(r#""material":0"#, r#""material":1"#)).unwrap_err();
        assert_eq!(error, GlbError::MaterialMissing(1));
        assert_eq!(error.to_string(), "material 1 does not exist");

        let error = read_glb(&texture_json(
            r#""baseColorTexture":{"index":0}"#,
            r#""baseColorTexture":{}"#,
        ))
        .unwrap_err();
        assert_eq!(error, GlbError::TextureIndex(0, "baseColorTexture"));
        assert_eq!(
            error.to_string(),
            "material 0's baseColorTexture names no texture index"
        );

        let error = read_glb(&texture_json(
            r#""bufferView":4,"mimeType""#,
            r#""mimeType""#,
        ))
        .unwrap_err();
        assert_eq!(error, GlbError::ImageWithoutData(0));
        assert_eq!(error.to_string(), "image 0 has no bufferView");

        let error = read_glb(&texture_json(
            r#""bufferView":4,"mimeType""#,
            r#""bufferView":9,"mimeType""#,
        ))
        .unwrap_err();
        assert_eq!(error, GlbError::ImageView(0, 9));

        let error =
            read_glb(&texture_json(r#""byteLength":332"#, r#""byteLength":999"#)).unwrap_err();
        assert_eq!(error, GlbError::ImageBuffer(0, 1139, 472));
        assert_eq!(
            error.to_string(),
            "image 0's bufferView ends at byte 1139 and the binary chunk is 472 bytes"
        );
    }

    // A field that is present and is not a non-negative integer is refused by
    // name: reading it as absent would silently take the default (`material` 0,
    // `texCoord` 0, the sampler default, texture 0, bufferView 0) and draw a
    // different image than the file names.
    //
    // MUT:malformed-material-read-as-absent — the material field read with
    // `Json::as_usize` again (silent default) reds the material rows.
    // MUT:malformed-texcoord-read-as-absent — the texCoord field read with
    // `Json::as_usize` again reds the texCoord rows.
    // MUT:malformed-texcoord-fraction-truncated — `integer` without its
    // `fract() == 0.0` test reads 1.5 as 1 and reds the 1.5 row.
    // MUT:malformed-negative-index-truncated — turning a negative index into 0
    // reds the -1 row.
    // MUT:malformed-sampler-read-as-absent — the sampler field read with
    // `Json::as_usize` again reds the sampler rows.
    // MUT:malformed-source-read-as-absent — the source field read with
    // `Json::as_usize` again reds the source rows.
    // MUT:malformed-buffer-view-read-as-absent — the bufferView field read with
    // `Json::as_usize` again reds the bufferView row.
    // MUT:malformed-sampler-value-read-as-absent — a non-number sampler field
    // read as absent (the old `field()`) reds the wrap/filter rows.
    #[test]
    fn a_present_but_malformed_texture_field_is_refused_by_name() {
        let cases = [
            (
                r#""baseColorTexture":{"index":0}"#,
                r#""baseColorTexture":{"index":0,"texCoord":1.5}"#,
                "baseColorTexture.texCoord",
            ),
            (
                r#""baseColorTexture":{"index":0}"#,
                r#""baseColorTexture":{"index":0,"texCoord":-1}"#,
                "baseColorTexture.texCoord",
            ),
            (r#""material":0"#, r#""material":0.5"#, "material"),
            (r#""sampler":0"#, r#""sampler":0.5"#, "texture.sampler"),
            (r#""wrapS":33071"#, r#""wrapS":"33071""#, "sampler.wrapS"),
            (r#""source":0"#, r#""source":0.5"#, "texture.source"),
            (
                r#""bufferView":4"#,
                r#""bufferView":0.5"#,
                "image.bufferView",
            ),
            (r#""wrapT":33071"#, r#""wrapT":null"#, "sampler.wrapT"),
            (
                r#""minFilter":9987"#,
                r#""minFilter":"9987""#,
                "sampler.minFilter",
            ),
            (
                r#""magFilter":9729"#,
                r#""magFilter":true"#,
                "sampler.magFilter",
            ),
            (r#""material":0"#, r#""material":-1"#, "material"),
            (r#""sampler":0"#, r#""sampler":-1"#, "texture.sampler"),
            (r#""source":0"#, r#""source":-1"#, "texture.source"),
        ];
        for (from, to, field) in cases {
            let error = read_glb(&texture_json(from, to)).unwrap_err();
            assert_eq!(error, GlbError::Malformed(field), "{from:?} -> {to:?}");
            assert!(
                error.to_string().contains(field),
                "the message names {field}: {error}"
            );
        }
    }

    // baseColorTexture.texCoord names the UV set it samples. This reader
    // carries TEXCOORD_0 only, so a texture naming another set is refused
    // rather than sampled from the wrong coordinates; texCoord 0 is read.
    //
    // MUT:texcoord-set-ignored - dropping the texCoord check reds this.
    #[test]
    fn a_base_color_texture_naming_another_uv_set_is_refused() {
        let spec = TexSpec {
            tex_coord: Some(1),
            ..TexSpec::default()
        };
        assert_eq!(
            read_glb(&tex_glb(&spec)).unwrap_err(),
            GlbError::TexCoordSet(0, "baseColorTexture", 1)
        );
        let spec = TexSpec {
            tex_coord: Some(0),
            ..TexSpec::default()
        };
        assert!(read_glb(&tex_glb(&spec)).unwrap().texture.is_some());
    }

    // read_mesh is the geometry-only half: it reads TEXCOORD_0 and decodes no
    // image, so a glb past the texture budget is still a mesh.
    #[test]
    fn the_geometry_only_reader_reads_the_uvs_and_decodes_no_image() {
        let mesh = read_mesh(include_bytes!("../scenes/texture.glb")).unwrap();
        assert_eq!(mesh.uvs.len(), 4);
        let wide = png_of(MAX_TEXTURE + 1, 1, 0, |_, _| [255, 255, 255, 255]);
        let bytes = tex_glb(&TexSpec {
            images: vec![wide],
            ..TexSpec::default()
        });
        assert_eq!(read_mesh(&bytes).unwrap().uvs.len(), 4);
        assert!(matches!(
            read_glb(&bytes).unwrap_err(),
            GlbError::TooLargeImage(0, _, _, _)
        ));
    }

    // ----------------------------------------------------------------
    // The animation half
    // ----------------------------------------------------------------

    /// A clip document: two named nodes (`arm-a`, `arm-b`), one channel on
    /// node 0, LINEAR, two keys at 0 and 1 seconds. The binary holds the two
    /// views the JSON points at; a test edits the JSON text to reach the
    /// shape it is about, the way the texture tests do.
    fn clip_document(kind: &str, times: &[f32], values: &[f32], path: &str) -> (String, Vec<u8>) {
        let mut bin: Vec<u8> = times.iter().flat_map(|t| t.to_le_bytes()).collect();
        let time_len = bin.len();
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let value_at = bin.len();
        let value_bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        bin.extend_from_slice(&value_bytes);
        let width = if kind == "VEC4" { 16 } else { 12 };
        let value_count = value_bytes.len() / width;
        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"nodes":[{{"name":"arm-a"}},{{"name":"arm-b"}}],"#,
                r#""animations":[{{"name":"Walk","channels":[{{"sampler":0,"target":{{"node":0,"path":"{path}"}}}}],"#,
                r#""samplers":[{{"input":0,"output":1,"interpolation":"LINEAR"}}]}}],"#,
                r#""accessors":[{{"bufferView":0,"componentType":5126,"count":{keys},"type":"SCALAR"}},"#,
                r#"{{"bufferView":1,"componentType":5126,"count":{value_count},"type":"{kind}"}}],"#,
                r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{time_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{value_at},"byteLength":{value_len}}}],"#,
                r#""buffers":[{{"byteLength":{bin_len}}}]}}"#
            ),
            path = path,
            keys = times.len(),
            value_count = value_count,
            kind = kind,
            time_len = time_len,
            value_at = value_at,
            value_len = value_bytes.len(),
            bin_len = bin.len(),
        );
        (json, bin)
    }

    /// The canonical clip document: translation on node 0 from (0,0,0) to
    /// (2,0,0) over one second, LINEAR.
    fn clip_fixture() -> (String, Vec<u8>) {
        clip_document(
            "VEC3",
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "translation",
        )
    }

    fn read_clip(json: &str, bin: &[u8]) -> Result<Vec<Clip>, GlbError> {
        read_animations(&parse_json(json).unwrap(), bin)
    }

    // The repository's clip fixture (`tools/make_glb.py clip`): the skin
    // fixture's two-joint rig, two morph targets, and three clips —
    // - `slide`: a LINEAR translation on arm-b from (1,0,0) to (3,0,0);
    // - `grow`: a LINEAR `weights` channel on `body`, two blocks of two;
    // - `arc`: a CUBICSPLINE translation on arm-a, three VEC3 rows a key.
    // Every number is the writer's: a reader that lost a clip, the target
    // node, or the interpolation draws the scene at the bind pose forever.
    //
    // MUT:gltf-clip-reads-first-node — resolving the target through node 0
    // instead of `target.node` reds the target assertion;
    // MUT:gltf-clip-drops-animations — answering no clips reds the length.
    #[test]
    fn the_clip_fixture_reads_its_named_channels() {
        let model = read_glb(include_bytes!("../scenes/clip.glb")).unwrap();
        assert_eq!(
            model.skin.as_ref().unwrap().joints,
            vec![1, 2],
            "the clip fixture carries skin.glb's rig"
        );
        assert_eq!(
            model.mesh.morph_targets.len(),
            2,
            "and two morph targets to weigh"
        );
        assert_eq!(
            model.animations.len(),
            3,
            "three clips: slide, grow and arc"
        );
        assert_eq!(
            model
                .animations
                .iter()
                .map(|clip| clip.name.as_deref())
                .collect::<Vec<_>>(),
            vec![Some("slide"), Some("grow"), Some("arc")]
        );
        let slide = &model.animations[0];
        assert_eq!(slide.channels.len(), 1, "one channel");
        let channel = &slide.channels[0];
        assert_eq!(
            channel.target, "arm-b",
            "node 2 by the name the file gives it"
        );
        assert_eq!(channel.path, ChannelPath::Translation);
        assert_eq!(channel.interpolation, Interpolation::Linear);
        assert_eq!(channel.times, vec![0.0, 2.0]);
        assert_eq!(
            channel.values,
            vec![[1.0, 0.0, 0.0, 0.0], [3.0, 0.0, 0.0, 0.0]],
            "the two VEC3 keys, the fourth slot zero"
        );

        let grow = &model.animations[1];
        let weights = &grow.channels[0];
        assert_eq!(weights.path, ChannelPath::Weights);
        assert_eq!(weights.target, "body", "the non-joint node draws the mesh");
        assert_eq!(weights.width, 2, "the mesh's two targets");
        assert_eq!(
            weights.values,
            vec![[0.0, 0.0, 0.0, 0.0], [1.0, 0.5, 0.0, 0.0]],
            "one block a key"
        );

        let arc = &model.animations[2];
        let cubic = &arc.channels[0];
        assert_eq!(cubic.target, "arm-a");
        assert_eq!(cubic.interpolation, Interpolation::CubicSpline);
        assert_eq!(cubic.values.len(), 6, "three rows a key");
        assert_eq!(cubic.values[1], [0.0, 1.0, 0.0, 0.0], "key 0's value");
        assert_eq!(cubic.values[4], [2.0, 1.0, 0.0, 0.0], "key 1's value");
        assert_eq!(
            model.mesh_node,
            Some(3),
            "node 3 draws mesh 0, the node a weights channel addresses"
        );
    }

    // A rotation channel's four numbers are glTF's (x, y, z, w) — the order
    // `Local::Trs`, `Pose::orientation` and `Mat4::trs` all use, so the reader
    // keeps them where they are. The second key is a quarter turn about z; a
    // reader that reordered them into (w, x, y, z) or swapped y and z would
    // answer a different turn, which `clip`'s own turn test measures on the
    // joint.
    //
    // MUT:gltf-clip-quaternion-reordered — writing [w, x, y, z] or swapping y
    // and z reds the second values assertion.
    #[test]
    fn a_rotation_channel_keeps_its_quaternion_in_x_y_z_w_order() {
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let (json, bin) = clip_document(
            "VEC4",
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, half, half],
            "rotation",
        );
        let clips = read_clip(&json, &bin).unwrap();
        let channel = &clips[0].channels[0];
        assert_eq!(channel.path, ChannelPath::Rotation);
        assert_eq!(
            channel.values[0],
            [0.0, 0.0, 0.0, 1.0],
            "identity is (x,y,z,w)=(0,0,0,1)"
        );
        assert_eq!(
            channel.values[1],
            [0.0, 0.0, half, half],
            "a quarter turn about z has y = 0 and z = w = sin 45°"
        );
    }

    /// A file about the weights path: ONE node (`body`) drawing mesh 0, a mesh
    /// whose primitive carries `targets` morph targets, and one clip `Grow`
    /// whose `weights` channel reads the flat `weights` list (one block a
    /// key). The binary holds the times, then the flat weights, the way glTF
    /// stores them.
    fn weights_document(times: &[f32], weights: &[f32], targets: usize) -> (String, Vec<u8>) {
        let mut bin: Vec<u8> = times.iter().flat_map(|t| t.to_le_bytes()).collect();
        let time_len = bin.len();
        while !bin.len().is_multiple_of(4) {
            bin.push(0);
        }
        let value_at = bin.len();
        bin.extend(weights.iter().flat_map(|v| v.to_le_bytes()));
        let target_list = vec![r#"{"POSITION":0}"#; targets].join(",");
        let json = format!(
            concat!(
                r#"{{"asset":{{"version":"2.0"}},"#,
                r#""nodes":[{{"name":"body","mesh":0}}],"#,
                r#""meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}},"targets":[{target_list}]}}]}}],"#,
                r#""animations":[{{"name":"Grow","channels":[{{"sampler":0,"target":{{"node":0,"path":"weights"}}}}],"#,
                r#""samplers":[{{"input":0,"output":1,"interpolation":"LINEAR"}}]}}],"#,
                r#""accessors":[{{"bufferView":0,"componentType":5126,"count":{keys},"type":"SCALAR"}},"#,
                r#"{{"bufferView":1,"componentType":5126,"count":{value_count},"type":"SCALAR"}}],"#,
                r#""bufferViews":[{{"buffer":0,"byteOffset":0,"byteLength":{time_len}}},"#,
                r#"{{"buffer":0,"byteOffset":{value_at},"byteLength":{value_len}}}],"#,
                r#""buffers":[{{"byteLength":{bin_len}}}]}}"#
            ),
            target_list = target_list,
            keys = times.len(),
            value_count = weights.len(),
            time_len = time_len,
            value_at = value_at,
            value_len = weights.len() * 4,
            bin_len = bin.len(),
        );
        (json, bin)
    }

    // `target.path = "weights"` animates a mesh's morph targets: the output
    // is one flat SCALAR list, read as one block of `n` weights a key (n the
    // mesh's target count), not a TRS row. The row keeps the block in its low
    // slots and the declaration `width` is n.
    //
    // MUT:clip-weights-row-order-swapped — writing each block's numbers back
    // to front reds the values assertion ([0.5, 1] for [1, 0.5]).
    #[test]
    fn a_weights_channel_reads_one_block_per_key() {
        let (json, bin) = weights_document(&[0.0, 1.0], &[0.0, 0.0, 1.0, 0.5], 2);
        let clips = read_clip(&json, &bin).unwrap();
        let channel = &clips[0].channels[0];
        assert_eq!(channel.path, ChannelPath::Weights);
        assert_eq!(channel.path.name(), "weights");
        assert_eq!(channel.width, 2, "the mesh's two targets are one block");
        assert_eq!(channel.interpolation, Interpolation::Linear);
        assert_eq!(
            channel.values,
            vec![[0.0, 0.0, 0.0, 0.0], [1.0, 0.5, 0.0, 0.0]],
            "one block a key, in the flat order glTF writes"
        );
    }

    // A CUBICSPLINE weights channel is three blocks a key — in-tangent, value,
    // out-tangent — so 2 keys of 2 targets is twelve numbers, six rows, and
    // the value of key 0 is row 1.
    //
    // MUT:clip-cubic-weights-transposed — reading the flat list as a
    // per-component layout reds the value rows.
    #[test]
    fn a_cubic_spline_weights_channel_reads_three_blocks_a_key() {
        let (json, bin) = weights_document(
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -1.0, 0.0, 2.0, 4.0, 0.0, 0.0],
            2,
        );
        let json = json.replace(
            r#""interpolation":"LINEAR""#,
            r#""interpolation":"CUBICSPLINE""#,
        );
        let clips = read_clip(&json, &bin).unwrap();
        let channel = &clips[0].channels[0];
        assert_eq!(channel.interpolation, Interpolation::CubicSpline);
        assert_eq!(channel.values.len(), 6, "three rows a key");
        assert_eq!(channel.width, 2);
        assert_eq!(channel.values[0], [0.0, 0.0, 0.0, 0.0], "key 0 in");
        assert_eq!(channel.values[1], [0.0, 0.0, 0.0, 0.0], "key 0 value");
        assert_eq!(channel.values[2], [1.0, 0.0, 0.0, 0.0], "key 0 out");
        assert_eq!(channel.values[3], [-1.0, 0.0, 0.0, 0.0], "key 1 in");
        assert_eq!(channel.values[4], [2.0, 4.0, 0.0, 0.0], "key 1 value");
    }

    // The same three-row layout for a VEC3 path: glTF writes key 0's
    // in-tangent, value and out-tangent before key 1's, and the reader keeps
    // that order rather than the accessor's bytes being read as two keys.
    //
    // MUT:clip-cubic-rows-reordered — writing the rows value-first reds the
    // in-tangent row.
    #[test]
    fn a_cubic_spline_channel_reads_three_values_a_key() {
        let rows = [
            [1.0f32, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [2.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [3.0, 1.0, 0.0],
            [0.0, 0.0, 0.0],
        ];
        let flat: Vec<f32> = rows.iter().flatten().copied().collect();
        let (json, bin) = clip_document("VEC3", &[0.0, 1.0], &flat, "translation");
        let json = json.replace(
            r#""interpolation":"LINEAR""#,
            r#""interpolation":"CUBICSPLINE""#,
        );
        let clips = read_clip(&json, &bin).unwrap();
        let channel = &clips[0].channels[0];
        assert_eq!(channel.interpolation, Interpolation::CubicSpline);
        assert_eq!(channel.values.len(), 6);
        assert_eq!(channel.values[0], [1.0, 0.0, 0.0, 0.0], "key 0 in");
        assert_eq!(channel.values[1], [0.0, 1.0, 0.0, 0.0], "key 0 value");
        assert_eq!(channel.values[2], [2.0, 0.0, 0.0, 0.0], "key 0 out");
        assert_eq!(channel.values[3], [-1.0, 0.0, 0.0, 0.0], "key 1 in");
        assert_eq!(channel.values[4], [3.0, 1.0, 0.0, 0.0], "key 1 value");
    }

    // A weights channel reads the width from the mesh its target node draws;
    // a flat list that is not a whole number of blocks, a node that draws no
    // mesh 0, a mesh with no targets and two channels on one node are each
    // refused by name — and the last one only inside one clip.
    //
    // MUT:clip-weights-width-from-columns — assuming 4 weights a row reds the
    // ragged row; MUT:clip-weights-target-unchecked — reading the width from
    // mesh 0 whatever the node names reds the off-mesh row.
    #[test]
    fn a_weights_channel_that_does_not_fit_the_mesh_is_refused_by_name() {
        let (json, bin) = weights_document(&[0.0, 1.0], &[0.0, 0.0, 1.0], 2);
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipWeightsCount(0, 0, 3, 2));
        assert!(error.to_string().contains("2-weight blocks"), "{error}");

        let no_mesh = json.replace(r#""name":"body","mesh":0"#, r#""name":"body""#);
        assert_eq!(
            read_clip(&no_mesh, &bin).unwrap_err(),
            GlbError::ClipWeightsNode(0, 0, 0)
        );

        let other_mesh = json.replace(r#""mesh":0"#, r#""mesh":1"#);
        assert_eq!(
            read_clip(&other_mesh, &bin).unwrap_err(),
            GlbError::ClipWeightsNode(0, 0, 0)
        );

        let (no_targets, bin) = weights_document(&[0.0], &[], 0);
        let error = read_clip(&no_targets, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipWeightsTargets(0, 0, 0));
        assert!(error.to_string().contains("0 morph targets"), "{error}");

        let (json, bin) = weights_document(&[0.0], &[1.0, 0.0], 2);
        let doubled = json.replace(
            r#""channels":[{"sampler":0,"target":{"node":0,"path":"weights"}}]"#,
            r#""channels":[{"sampler":0,"target":{"node":0,"path":"weights"}},{"sampler":0,"target":{"node":0,"path":"weights"}}]"#,
        );
        assert_ne!(doubled, json, "the channels list was rewritten");
        assert_eq!(
            read_clip(&doubled, &bin).unwrap_err(),
            GlbError::DuplicateWeights(0, 0)
        );
    }

    // CUBICSPLINE's row count is three a key, and one row a key for the other
    // two interpolations: a cubic output that is not three times the keys, and
    // a LINEAR output that carries three rows, are both refused with the row
    // count and the key count.
    //
    // MUT:clip-cubic-row-count-unchecked — dropping the `rows_a_key` test
    // reds the cubic row.
    #[test]
    fn a_cubic_spline_output_whose_row_count_is_not_three_times_the_keys_is_refused() {
        let (json, bin) = clip_document(
            "VEC3",
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "translation",
        );
        let cubic = json.replace(
            r#""interpolation":"LINEAR""#,
            r#""interpolation":"CUBICSPLINE""#,
        );
        let error = read_clip(&cubic, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipValueCount(0, 0, 2, 2));
        assert!(error.to_string().contains("CUBICSPLINE three"), "{error}");
    }

    // A path this reader does not know (or none at all), a channel targeting
    // a node the file does not have, and one naming a sampler the clip does
    // not have are each refused by name with the index or spelling it wrote.
    //
    // MUT:clip-path-accepted — falling back to Translation for an unknown
    // path reds the ClipPath row; MUT:gltf-clip-node-unchecked — keeping a
    // missing node's key instead of refusing reds the ClipNode row;
    // MUT:clip-sampler-unchecked — a missing sampler read as the first one
    // reds the ClipSampler row.
    #[test]
    fn a_channel_naming_an_unknown_path_node_or_sampler_is_refused() {
        let (json, bin) = clip_fixture();
        let tangent = json.replace(r#""path":"translation""#, r#""path":"tangent""#);
        let error = read_clip(&tangent, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipPath(0, 0, "tangent".into()));
        assert!(error.to_string().contains("tangent"), "{error}");

        let missing_path = json.replace(r#","path":"translation""#, "");
        assert_eq!(
            read_clip(&missing_path, &bin).unwrap_err(),
            GlbError::ClipPath(0, 0, String::new()),
            "a channel with no path names nothing"
        );

        let node = json.replace(r#""node":0"#, r#""node":2"#);
        let error = read_clip(&node, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipNode(0, 0, 2, 2), "two nodes: 0 and 1");
        assert!(error.to_string().contains("targets node 2"), "{error}");

        let sampler = json.replace(r#""sampler":0"#, r#""sampler":3"#);
        let error = read_clip(&sampler, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipSampler(0, 0, 3));
        assert!(error.to_string().contains("names sampler 3"), "{error}");
    }

    // An interpolation this reader does not know is refused with its own
    // string; a sampler that writes none is LINEAR (glTF's default) and STEP
    // is read as Step. CUBICSPLINE is read — with the output rows a key glTF
    // writes for it (`a_cubic_spline_channel_reads_three_values_a_key`).
    //
    // MUT:clip-interpolation-unknown-accepted — reading an unknown name as
    // LINEAR reds the CUBIC row; MUT:clip-interpolation-default-step —
    // defaulting an omitted interpolation to Step reds the omitted row;
    // MUT:clip-step-read-as-linear — reading STEP as Linear reds the last row.
    #[test]
    fn an_interpolation_this_reader_does_not_know_is_refused() {
        let (json, bin) = clip_fixture();
        let other = json.replace(r#""interpolation":"LINEAR""#, r#""interpolation":"CUBIC""#);
        assert_eq!(
            read_clip(&other, &bin).unwrap_err(),
            GlbError::ClipInterpolation(0, 0, "CUBIC".into())
        );

        let omitted = json.replace(r#","interpolation":"LINEAR""#, "");
        assert_eq!(
            read_clip(&omitted, &bin).unwrap()[0].channels[0].interpolation,
            Interpolation::Linear,
            "an omitted interpolation is LINEAR"
        );

        let step = json.replace(r#""interpolation":"LINEAR""#, r#""interpolation":"STEP""#);
        assert_eq!(
            read_clip(&step, &bin).unwrap()[0].channels[0].interpolation,
            Interpolation::Step
        );
    }

    // Two clips with the same name: `animation = "Walk"` would pick whichever
    // came first, so the file is refused with the name. Two clips the file
    // leaves unnamed are not a collision — neither can be chosen anyway.
    //
    // MUT:clip-duplicate-names-accepted — dropping the name check reds the
    // DuplicateClip assertion.
    #[test]
    fn two_clips_with_the_same_name_are_refused() {
        let (json, bin) = clip_fixture();
        let start = json.find(r#""animations":["#).unwrap() + r#""animations":["#.len();
        let end = json.find(r#"],"accessors""#).unwrap() + 1;
        let two = json.replacen(
            &json[start..end - 1],
            &format!("{},{}", &json[start..end - 1], &json[start..end - 1]),
            1,
        );
        let error = read_clip(&two, &bin).unwrap_err();
        assert_eq!(error, GlbError::DuplicateClip("Walk".into()));
        assert!(error.to_string().contains("Walk"), "{error}");
    }

    // A sampler's input is SCALAR f32, non-empty and strictly increasing: a
    // repeated time divides by zero, an unordered one reads the wrong
    // segment, and a NaN compares false against everything. A wrong declared
    // type and a buffer shorter than the accessor declares (fewer keys read
    // than written) are refused too.
    //
    // MUT:clip-times-order-unchecked — dropping the strictly-increasing test
    // reds the equal row (the NaN row is the same expression);
    // MUT:clip-input-type-unchecked — dropping the declared pair reds the
    // VEC3 row; MUT:clip-key-count-unchecked — dropping the declared count
    // check reds the truncated row; MUT:clip-empty-keys-accepted — dropping
    // the empty check reds the no-keys row.
    #[test]
    fn a_sampler_whose_times_are_not_usable_is_refused_by_name() {
        let (json, bin) = clip_document(
            "VEC3",
            &[1.0, 1.0],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "translation",
        );
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipTimes(0, 0, 1, 1.0, 1.0));
        assert!(
            error.to_string().contains("not strictly increasing"),
            "{error}"
        );

        let (json, bin) = clip_document(
            "VEC3",
            &[2.0, 1.0],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "translation",
        );
        assert_eq!(
            read_clip(&json, &bin).unwrap_err(),
            GlbError::ClipTimes(0, 0, 1, 1.0, 2.0)
        );

        let (json, bin) = clip_document(
            "VEC3",
            &[0.0, f32::NAN],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "translation",
        );
        let error = read_clip(&json, &bin).unwrap_err();
        assert!(
            matches!(error, GlbError::ClipTimes(0, 0, 1, time, _) if time.is_nan()),
            "a NaN key is not a time: {error:?}"
        );

        let (json, bin) = clip_fixture();
        let vec3_times = json.replace(r#""type":"SCALAR""#, r#""type":"VEC3""#);
        assert_eq!(
            read_clip(&vec3_times, &bin).unwrap_err(),
            GlbError::ClipInput(0, 0, "VEC3 5126".into())
        );

        let (json, mut short) = clip_fixture();
        short.truncate(4);
        let error = read_clip(&json, &short).unwrap_err();
        assert_eq!(error, GlbError::ClipKeyCount(0, 0, 1, 2));
        assert!(error.to_string().contains("declares 2"), "{error}");

        let (json, bin) = clip_document("VEC3", &[], &[], "translation");
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipEmpty(0, 0));
    }

    // A channel's output is the row its path wants — VEC3 f32 for translation
    // and scale, VEC4 f32 for rotation — and there is one row a key. A VEC4
    // translation and a VEC3 rotation are refused by name (the message names
    // the path and the declared pair), and a value count that differs from the
    // key count is refused with both numbers.
    //
    // MUT:clip-output-width-unchecked — skipping the declared pair reds the
    // first two rows; MUT:clip-value-count-unchecked — dropping the count
    // test reds the last row.
    #[test]
    fn a_channel_whose_output_does_not_match_its_path_is_refused_by_name() {
        let (json, bin) = clip_document(
            "VEC4",
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            "translation",
        );
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(
            error,
            GlbError::ClipOutput(0, 0, "translation", "VEC4 5126".into())
        );
        assert!(
            error.to_string().contains("VEC4 f32 for rotation"),
            "{error}"
        );

        let (json, bin) = clip_document(
            "VEC3",
            &[0.0, 1.0],
            &[0.0, 0.0, 0.0, 2.0, 0.0, 0.0],
            "rotation",
        );
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(
            error,
            GlbError::ClipOutput(0, 0, "rotation", "VEC3 5126".into())
        );

        let (json, bin) = clip_document("VEC3", &[0.0, 1.0], &[0.0, 0.0, 0.0], "translation");
        let error = read_clip(&json, &bin).unwrap_err();
        assert_eq!(error, GlbError::ClipValueCount(0, 0, 1, 2));
        assert!(
            error.to_string().contains("1 output rows for 2 keys"),
            "{error}"
        );
    }

    // The three paths each answer their own name — translation and scale
    // read VEC3, rotation VEC4 — so a reader that folded two of them together
    // is visible at parse.
    //
    // MUT:clip-path-folded — reading `scale` as Translation (or rotation as
    // scale) reds a row.
    #[test]
    fn the_three_paths_each_read_their_own_name() {
        let vec3 = [0.0f32, 0.0, 0.0, 2.0, 0.0, 0.0];
        let vec4 = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
        for (path, kind, values, want) in [
            ("translation", "VEC3", &vec3[..], ChannelPath::Translation),
            ("scale", "VEC3", &vec3[..], ChannelPath::Scale),
            ("rotation", "VEC4", &vec4[..], ChannelPath::Rotation),
        ] {
            let (json, bin) = clip_document(kind, &[0.0, 1.0], values, path);
            let clips = read_clip(&json, &bin).unwrap();
            assert_eq!(clips[0].channels[0].path, want, "{path}");
            assert_eq!(clips[0].channels[0].path.name(), path, "{path}");
        }
    }

    // What an empty file says: no `animations` key and an empty list both
    // read no clips; a clip with no `channels` key is kept and poses nothing;
    // a channel on a node with no name answers `#<index>` (the spelling `skin`
    // and `morph` use); a clip with no `name` stays unnamed, so no document
    // can choose it.
    //
    // MUT:gltf-clip-unnamed-node-dropped — answering the empty key for a node
    // with no name reds the #0 assertion.
    #[test]
    fn an_empty_animation_list_and_an_unnamed_node_are_read_as_they_are() {
        let none = parse_json(r#"{"asset":{"version":"2.0"}}"#).unwrap();
        assert!(
            read_animations(&none, &[]).unwrap().is_empty(),
            "no animations key reads no clips"
        );
        let empty_list = parse_json(r#"{"animations":[]}"#).unwrap();
        assert!(read_animations(&empty_list, &[]).unwrap().is_empty());
        let no_channels = parse_json(r#"{"animations":[{"name":"Still"}]}"#).unwrap();
        let clips = read_animations(&no_channels, &[]).unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].name.as_deref(), Some("Still"));
        assert!(
            clips[0].channels.is_empty(),
            "a clip with no channels poses nothing"
        );

        let (json, bin) = clip_fixture();
        let unnamed_node = json.replace(r#""name":"arm-a""#, r#""name":"""#);
        let clips = read_clip(&unnamed_node, &bin).unwrap();
        assert_eq!(
            clips[0].channels[0].target, "#0",
            "a node the file gives no name answers by its index"
        );

        let unnamed_clip = json.replace(r#""name":"Walk","#, "");
        assert_eq!(read_clip(&unnamed_clip, &bin).unwrap()[0].name, None);
    }

    // A clip field that is present and the wrong shape is refused by name,
    // not quietly read as an empty animation list: a non-array `animations`,
    // a non-array `channels`, a channel with no `target`, no `target.node`,
    // no `sampler`, and a sampler with no `input` are each `Malformed` with
    // the field that failed.
    //
    // MUT:clip-animations-malformed-defaulted — a non-array `animations`
    // answered as no clips reds the first row.

    // A clip entry that is not an object, and a `name` that is present but not
    // a string, are each refused by name. Read as anonymous instead, the clip
    // could never be chosen by `animation = ".."` and the scene would draw the
    // bind pose forever with `data-clip` claiming nothing plays.
    //
    // MUT:clip-name-shape-defaulted — reading a number name as anonymous reds
    // the second assertion.
    #[test]
    fn a_malformed_clip_name_is_refused_by_name() {
        assert_eq!(
            read_clip(r#"{"animations":[5]}"#, &[]).unwrap_err(),
            GlbError::Malformed("animations[]"),
        );
        assert_eq!(
            read_clip(r#"{"animations":[{"name":5,"channels":[]}]}"#, &[],).unwrap_err(),
            GlbError::Malformed("animation.name"),
        );
        // An absent or null name is still the anonymous clip.
        assert!(read_clip(r#"{"animations":[{"channels":[]}]}"#, &[]).is_ok());
        assert!(read_clip(r#"{"animations":[{"name":null,"channels":[]}]}"#, &[],).is_ok());
    }

    // An UNNAMED joint is asked by its glTF NODE index — the same spelling a
    // clip channel's unnamed target writes. This is only observable when the
    // palette's joint order differs from the node order: slot 0's joint is node
    // 2 here, so a palette keyed `#<slot>` would ask `#0`, hear nothing, and
    // leave the joint at its bind pose while `data-clip` claimed playback (the
    // seat that found this built exactly such a file).
    //
    // MUT:unnamed-joint-keyed-by-slot — keying the palette by the slot reds
    // the keys assertion (the clip would miss the joint).
    #[test]
    fn an_unnamed_joints_clip_channel_meets_the_palette_by_node_index() {
        let spec = SkinSpec {
            component: 5121,
            name_joints: false,
            joints_order_swapped: true,
            ..SkinSpec::default()
        };
        let skin = read_glb(&skin_glb(&spec)).unwrap().skin.unwrap();
        // The file's joints read [2, 1] in slots — deliberately not node order
        // — and the keys follow each joint's own node, not the slot.
        assert_eq!(skin.joints, vec![2, 1]);
        assert_eq!(
            crate::skin::joint_key(&skin, 0),
            "#2",
            "slot 0's joint is node 2, and an unnamed node is `#<node index>`"
        );
        assert_eq!(crate::skin::joint_key(&skin, 1), "#1");
    }

    #[test]
    fn a_present_but_malformed_animation_field_is_refused_by_name() {
        let cases = [
            (r#"{"animations":{}}"#.to_owned(), "animations"),
            (
                r#"{"animations":[{"name":"A","channels":{}}]}"#.to_owned(),
                "animation.channels",
            ),
            (
                r#"{"animations":[{"name":"A","channels":[{"sampler":0}]}]}"#.to_owned(),
                "channel.target",
            ),
            (
                r#"{"animations":[{"name":"A","channels":[{"sampler":0,"target":{"path":"translation"}}]}]}"#.to_owned(),
                "channel.target.node",
            ),
            (
                r#"{"animations":[{"name":"A","channels":[{"target":{"node":0,"path":"translation"}}]}]}"#.to_owned(),
                "channel.sampler",
            ),
            (
                r#"{"nodes":[{"name":"a"}],"animations":[{"name":"A","channels":[{"sampler":0,"target":{"node":0,"path":"translation"}}],"samplers":[{"output":1}]}]}"#.to_owned(),
                "sampler.input",
            ),
        ];
        for (json, field) in cases {
            let error = read_clip(&json, &[]).unwrap_err();
            assert_eq!(error, GlbError::Malformed(field), "{json}");
            assert!(
                error.to_string().contains(field),
                "the message names {field}: {error}"
            );
        }
    }
}
