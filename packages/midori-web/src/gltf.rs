//! The smallest glTF 2.0 binary reader that draws something: one mesh, one
//! primitive, `POSITION` / `NORMAL` / u16-or-u32 indices, up to [`MAX_MORPH`]
//! morph targets and one skin of at most [`MAX_JOINTS`] joints, no textures.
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
//! `anim.morph` drives it.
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
//! name, and the file's own `animations` are not read at all — a joint stays
//! where the file's node tree puts it until a pose (or the clip slice this
//! reader is waiting on) moves it.

#![forbid(unsafe_code)]

use crate::math::Mat4;

/// How many morph targets one mesh may carry, which is also how many attribute
/// slots the shader gives them (`a_morph0..3` at locations 2..=5).
///
/// Four is a budget chosen here, not a limit of the API: a WebGL 2 context
/// guarantees sixteen vertex attribute slots (WebGL 1 guarantees eight, and
/// this program is `#version 300 es` on a `Webgl2` context). Position and
/// normal hold two, these four hold six, one skin's `a_joints0` / `a_weights0`
/// hold two more (`gl::JOINTS_LOCATION`, `gl::WEIGHTS_LOCATION`), and the
/// eight left over are what a later slice's `TEXCOORD_0`, tangent and colour will
/// draw on. Raising the budget means a fifth `a_morph` attribute, its uniform
/// and a fifth term in the vertex shader; no scene in this repository asks for
/// one, and a file with more than four is refused by name rather than drawn
/// with its last targets silently ignored.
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

/// A triangle mesh as the GPU takes it: positions and normals interleaved per
/// vertex, the index buffer, and the morph targets.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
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
        "accessor {0} is {1}, this reader reads VEC3 f32, VEC4 f32 or u8 or u16, MAT4 f32 and SCALAR u16 or u32"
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
    Ok(Model { mesh, skin })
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
        indices,
        morph_targets,
        joints,
        weights,
    })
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

fn read_u32(bytes: &[u8]) -> Vec<u32> {
    let (chunks, _rest) = bytes.as_chunks::<4>();
    chunks.iter().map(|c| u32::from_le_bytes(*c)).collect()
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
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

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
            joint_nodes.push_str(&format!(
                "{{\"name\":\"joint{at}\",\"translation\":[{at},0,0]}},"
            ));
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
}
