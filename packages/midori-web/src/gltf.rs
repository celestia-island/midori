//! The smallest glTF 2.0 binary reader that draws something: one mesh, one
//! primitive, `POSITION` / `NORMAL` / u16-or-u32 indices and up to
//! [`MAX_MORPH`] morph targets, no textures, no skin.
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

#![forbid(unsafe_code)]

/// How many morph targets one mesh may carry, which is also how many attribute
/// slots the shader gives them (`a_morph0..3` at locations 2..=5).
///
/// Four is a budget chosen here, not a limit of the API: a WebGL 2 context
/// guarantees sixteen vertex attribute slots (WebGL 1 guarantees eight, and
/// this program is `#version 300 es` on a `Webgl2` context). Position and
/// normal hold two, these four hold six, and the ten left over are what a
/// later slice's `TEXCOORD_0`, tangent, colour and skin (joints and weights)
/// will draw on. Raising the budget means a fifth `a_morph` attribute, its
/// uniform and a fifth term in the vertex shader; no scene in this repository
/// asks for one, and a file with more than four is refused by name rather
/// than drawn with its last targets silently ignored.
pub const MAX_MORPH: usize = 4;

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
    #[error("accessor {0} is {1}, this reader reads VEC3 f32 and SCALAR u16 or u32")]
    UnsupportedAccessor(usize, String),
    #[error("mesh {0} has {1} morph targets; this reader draws at most 4")]
    TooManyMorphTargets(usize, usize),
    #[error("morph target {0} of mesh 0 moves {1} vertices; the mesh has {2}")]
    MorphVertexCount(usize, usize, usize),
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
    let end = (offset + length * width).min(bin.len());
    Ok((&bin[offset.min(bin.len())..end], width))
}

/// Read mesh 0, primitive 0, as a `Mesh`: its vertices, its indices and its
/// morph targets (at most `MAX_MORPH`, refused by name beyond).
pub fn read_mesh(bytes: &[u8]) -> Result<Mesh, GlbError> {
    let (json, bin) = chunks(bytes)?;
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

    let positions = read_vec3(view(bin, &json, position_index)?.0);
    let normals = match normal_index {
        Some(i) => read_vec3(view(bin, &json, i)?.0),
        None => positions.iter().map(|_| [0.0, 1.0, 0.0]).collect(),
    };
    let indices = match index_index {
        Some(i) => {
            let (bytes, width) = view(bin, &json, i)?;
            // A u16 or a u32 index list, by the accessor's own component type.
            if width == 4 {
                read_u32(bytes)
            } else {
                read_u16(bytes)
            }
        }
        None => (0..positions.len() as u32).collect(),
    };
    let morph_targets = read_targets(&json, bin, prim, positions.len())?;
    Ok(Mesh {
        positions,
        normals,
        indices,
        morph_targets,
    })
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
}
