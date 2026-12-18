//! The smallest glTF 2.0 binary reader that draws something: one mesh, one
//! primitive, `POSITION` / `NORMAL` / indices, no textures, no skin, no morph.
//!
//! Why not a crate: `gltf` pulls `gltf-json` and a hundred types this never
//! names, and the whole point of this crate is a closure that compiles on
//! `wasm32-wasip2`. The format's binary layout is small enough to read by hand,
//! and every reader here says what it refused by name.

#![forbid(unsafe_code)]

/// A triangle mesh as the GPU takes it: positions and normals interleaved per
/// vertex, and the index buffer.
#[allow(missing_docs)] // a field or variant is its own name
#[derive(Debug, Clone, PartialEq)]
pub struct Mesh {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub indices: Vec<u32>,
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
    #[error("accessor {0} is {1}, this reader reads VEC3 f32 and SCALAR u16")]
    UnsupportedAccessor(usize, String),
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

fn view<'a>(bin: &'a [u8], json: &Json, accessor_index: usize) -> Result<&'a [u8], GlbError> {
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
        _ => {
            return Err(GlbError::UnsupportedAccessor(
                accessor_index,
                format!("{kind} {component}"),
            ));
        }
    };
    let end = (offset + length * width).min(bin.len());
    Ok(&bin[offset.min(bin.len())..end])
}

/// Read mesh 0, primitive 0, as a `Mesh`.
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

    let positions = read_vec3(view(bin, &json, position_index)?);
    let normals = match normal_index {
        Some(i) => read_vec3(view(bin, &json, i)?),
        None => positions.iter().map(|_| [0.0, 1.0, 0.0]).collect(),
    };
    let indices = match index_index {
        Some(i) => read_u16(view(bin, &json, i)?),
        None => (0..positions.len() as u32).collect(),
    };
    Ok(Mesh {
        positions,
        normals,
        indices,
    })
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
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
