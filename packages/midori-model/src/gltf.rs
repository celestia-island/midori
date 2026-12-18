//! What a glTF file says about its own scenes, without loading it.
//!
//! A scene document names a model file and, optionally, which scene inside it
//! to show. The loader is the authority on whether that file can be drawn, but
//! it can only answer *after* the file is read — and by then a window is open
//! and a person is waiting for a picture. So the document check reads the
//! scenes table itself, out of the same two container shapes the loader
//! accepts:
//!
//! - **`.glb`** — a 12-byte header (`glTF`, version, total length) followed by
//!   chunks; the first chunk's type is `JSON`. Only that chunk is read, so a
//!   model with a 600 MB buffer chunk costs the check nothing.
//! - **`.gltf`** — the whole file *is* the JSON document; external `.bin` and
//!   image files are named relative to it, and the asset server resolves them
//!   against the same root the scene sits in.
//!
//! What this is not: a validator. It answers one question — how many scenes are
//! there, and which one does the file nominate — because that is the question a
//! document can get wrong before anything is drawn.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// The glTF JSON schema's *shape*, from the parser Bevy already links.
///
/// `bevy::gltf` is `bevy_gltf`, which re-exports the `gltf` crate as
/// `bevy::gltf::gltf`; that re-exports `gltf_json` as `json`. Its `Root` is
/// the struct the loader deserialises — but deserialising it is not the
/// loader's whole check. `Root` requires `asset` and `asset.version` and
/// takes `scene` only as an unsigned index, so a JSON document missing those
/// is refused here by name; the loader, which runs `from_slice` with
/// validation on top, refuses the same files and more (dangling references,
/// out-of-range accessors). So this check is a *subset* of what the loader
/// will accept, read earlier: nothing gets past `validate` that the loader
/// would take, and the reverse is the point. (A first comment called this
/// "the schema the loader reads", which is true of the struct and not of
/// acceptance.) Using it rather than a hand-written
/// struct means a field's meaning cannot drift from the loader's — and the
/// plugin needs no JSON crate of its own (the first version declared
/// `serde_json` and justified it with "`Gltf::from_slice` is feature-gated",
/// which was true and beside the point: `Root` is not gated, and is what the
/// loader's own `from_slice_without_validation` hands a `Document`).
use bevy::gltf::gltf::json::deserialize::from_slice;
use bevy::gltf::gltf::json::{Index, Root};

/// The four bytes a binary glTF starts with.
const GLB_MAGIC: [u8; 4] = *b"glTF";
/// A GLB header: magic, version, total length.
const GLB_HEADER_LEN: u64 = 12;
/// A chunk header: its length, then its type.
const CHUNK_HEADER_LEN: u64 = 8;
/// The JSON chunk's type, little-endian: the bytes `JSON`.
const JSON_CHUNK: u32 = 0x4E4F_534A;
/// The only container version this inspector understands.
const GLB_VERSION: u32 = 2;
/// How much of a JSON document this check will read.
///
/// A scene table is small: it is a list of scenes, each a list of node
/// indices. A glTF's JSON grows with its accessors and materials, not with
/// its scenes, and the files in this repository's own fixtures are under 2 KiB.
/// The limit was 64 MiB at first, which on a render path — this check runs at
/// `run` as well as at `validate` — meant reading up to that much per model
/// node for the sake of a few hundred bytes, twice (the loader reads the same
/// file again). At 4 MiB a real model's table is always inside the budget and
/// the duplicate read is not worth measuring; past it the count is reported as
/// unknown rather than guessed, and `lib.rs` says what that leaves open.
const JSON_LIMIT: u64 = 4 * 1024 * 1024;

/// The scenes a glTF file declares.
///
/// Everything here comes from the file, not from the scene document: it is
/// what the model offers, which is what the document's `scene` index has to be
/// checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneTable {
    /// How many scenes the file declares (`scenes.len()`, or 0 when the key is
    /// absent — a glTF without `scenes` has nothing to show).
    pub scenes: usize,
    /// The scene the file itself nominates (`scene`), when it does.
    pub default_scene: Option<usize>,
}

impl SceneTable {
    /// Whether `index` names a scene this file has.
    pub fn contains(&self, index: usize) -> bool {
        index < self.scenes
    }

    /// The indices this file has, as a range to print in an error: `0..=1`.
    /// A file with no scenes has no such range, which is why it is an option.
    pub fn indices(&self) -> Option<std::ops::RangeInclusive<usize>> {
        (self.scenes > 0).then(|| 0..=self.scenes - 1)
    }
}

/// Why a file could not be inspected. The message always names the file, and
/// the caller turns it into a document issue against the node that named it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectError(pub String);

impl std::fmt::Display for InspectError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Reads the scenes table of the glTF file at `path`.
///
/// `Ok(None)` means the document is too large to count within
/// [`JSON_LIMIT`] — the check declines rather than guesses. `Err` means the
/// file is not a glTF container this reader understands, and the message says
/// which of the two shapes it failed to be.
pub fn scenes_in(path: &Path) -> Result<Option<SceneTable>, InspectError> {
    let mut file =
        File::open(path).map_err(|err| InspectError(format!("cannot be read: {err}")))?;
    let mut magic = [0u8; 4];
    let head = read_up_to(&mut file, &mut magic)?;
    if head == magic.len() && magic == GLB_MAGIC {
        return read_binary(&mut file);
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|err| InspectError(format!("cannot be read: {err}")))?;
    read_json(&mut file)
}

/// Reads a `.glb`: the header, then the chunks, taking only the JSON one.
fn read_binary(file: &mut File) -> Result<Option<SceneTable>, InspectError> {
    let mut header = [0u8; 8];
    let head = read_up_to(file, &mut header)?;
    if head < header.len() {
        return Err(InspectError(
            "is a `glTF` file that stops inside its header".to_owned(),
        ));
    }
    let version = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    if version != GLB_VERSION {
        return Err(InspectError(format!(
            "is a glTF {version} container; only version {GLB_VERSION} is read"
        )));
    }
    let total = u32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    let mut remaining = u64::from(total).saturating_sub(GLB_HEADER_LEN);
    // The chunks come in order; the JSON one is first by spec, but a file that
    // leads with something else is still read — the loop simply skips it.
    while remaining >= CHUNK_HEADER_LEN {
        let mut chunk_header = [0u8; 8];
        let head = read_up_to(file, &mut chunk_header)?;
        if head < chunk_header.len() {
            return Err(InspectError("ends inside a chunk header".to_owned()));
        }
        remaining = remaining.saturating_sub(CHUNK_HEADER_LEN);
        let length = u32::from_le_bytes([
            chunk_header[0],
            chunk_header[1],
            chunk_header[2],
            chunk_header[3],
        ]);
        let kind = u32::from_le_bytes([
            chunk_header[4],
            chunk_header[5],
            chunk_header[6],
            chunk_header[7],
        ]);
        if kind == JSON_CHUNK {
            if u64::from(length) > JSON_LIMIT {
                // A scene table is small even when the file is not; a JSON
                // chunk this big is a file this check declines to read.
                return Ok(None);
            }
            return parse_chunk(file, length);
        }
        // Not the JSON chunk: step over it without reading it.
        file.seek(SeekFrom::Current(i64::from(length)))
            .map_err(|err| InspectError(format!("cannot be read: {err}")))?;
        remaining = remaining.saturating_sub(u64::from(length));
    }
    Err(InspectError(
        "is a `glTF` file with no JSON chunk".to_owned(),
    ))
}

/// Reads exactly `length` bytes of JSON out of the container.
fn parse_chunk(file: &mut File, length: u32) -> Result<Option<SceneTable>, InspectError> {
    let mut json = vec![0u8; length as usize];
    read_exactly(file, &mut json)?;
    parse(&json)
}

/// Reads a `.gltf`: the file as a whole is the JSON document.
fn read_json(file: &mut File) -> Result<Option<SceneTable>, InspectError> {
    let mut json = Vec::new();
    let mut bounded = file.take(JSON_LIMIT + 1);
    bounded
        .read_to_end(&mut json)
        .map_err(|err| InspectError(format!("cannot be read: {err}")))?;
    if json.len() as u64 > JSON_LIMIT {
        return Ok(None);
    }
    parse(&json)
}

/// Counts the scenes a JSON document declares.
///
/// A file that is not JSON at all answers "is neither a glTF binary nor glTF
/// JSON", naming the parse failure — the usual cause is a truncated download or
/// the wrong file entirely, and both are worth saying out loud.
fn parse(json: &[u8]) -> Result<Option<SceneTable>, InspectError> {
    let document: Root = from_slice(json)
        .map_err(|err| InspectError(format!("is neither a glTF binary nor glTF JSON: {err}")))?;
    Ok(Some(SceneTable {
        scenes: document.scenes.len(),
        // `Index::value()` is the number the file wrote.
        default_scene: document.scene.as_ref().map(Index::value),
    }))
}

/// Reads as much as the buffer holds, stopping early at end of file.
fn read_up_to(file: &mut File, buffer: &mut [u8]) -> Result<usize, InspectError> {
    let mut filled = 0;
    while filled < buffer.len() {
        match file.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(err) => return Err(InspectError(format!("cannot be read: {err}"))),
        }
    }
    Ok(filled)
}

/// Reads a whole buffer, or fails: a short read here is a truncated file, and
/// a truncated file must not be counted as a short one.
fn read_exactly(file: &mut File, buffer: &mut [u8]) -> Result<(), InspectError> {
    let filled = read_up_to(file, buffer)?;
    if filled < buffer.len() {
        return Err(InspectError("ends inside its JSON chunk".to_owned()));
    }
    Ok(())
}

/// Test fixtures: `.glb` bytes built by hand, so a test can describe a
/// container this crate will never write.
#[cfg(test)]
pub(crate) mod testing {
    use super::{CHUNK_HEADER_LEN, GLB_HEADER_LEN, GLB_MAGIC, JSON_CHUNK};

    /// A `.glb` holding `scenes` (one `{"nodes":[0]}` per entry) and nominating
    /// `default`, exactly as the container format lays it out.
    pub(crate) fn binary_with(scenes: &str, default: Option<usize>) -> Vec<u8> {
        let default = default
            .map(|index| format!(r#""scene": {index},"#))
            .unwrap_or_default();
        let json = format!(r#"{{"asset":{{"version":"2.0"}},{default}"scenes":[{scenes}]}}"#);
        let mut json = json.into_bytes();
        while json.len() % 4 != 0 {
            json.push(b' ');
        }
        let mut out = Vec::new();
        out.extend_from_slice(&GLB_MAGIC);
        let total = GLB_HEADER_LEN + CHUNK_HEADER_LEN + json.len() as u64;
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(&JSON_CHUNK.to_le_bytes());
        out.extend_from_slice(&json);
        out
    }

    /// A `.glb` with exactly one scene, which is the smallest file the plugin
    /// will accept: one scene, one node, no meshes. Whether it draws anything
    /// is not this file's business — whether the document's `scene = N` names
    /// one of its scenes is.
    pub(crate) fn one_scene() -> Vec<u8> {
        binary_with(r#"{"nodes":[0]}"#, None)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::testing::binary_with;
    use super::*;
    use std::path::PathBuf;

    /// A scratch file that removes itself.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let path =
                std::env::temp_dir().join(format!("midori-gltf-{}-{name}", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    #[test]
    fn a_binary_file_is_counted_without_reading_its_buffers() {
        // Two scenes, and the file nominates the second.
        let scratch = Scratch::new(
            "two.glb",
            &binary_with(r#"{"nodes":[0]},{"nodes":[]}"#, Some(1)),
        );
        let table = scenes_in(scratch.path()).unwrap().unwrap();
        assert_eq!(table.scenes, 2);
        assert_eq!(table.default_scene, Some(1));
        assert!(table.contains(1));
        // The whole point of the index check: one past the end is not a scene.
        assert!(!table.contains(2));
        assert_eq!(table.indices(), Some(0..=1));
    }

    #[test]
    fn a_json_file_is_counted_the_same_way() {
        // The `.gltf` shape: the file itself is the document.
        let scratch = Scratch::new(
            "one.gltf",
            br#"{"asset":{"version":"2.0"},"scenes":[{"nodes":[]}]}"#,
        );
        let table = scenes_in(scratch.path()).unwrap().unwrap();
        assert_eq!(table.scenes, 1);
        assert_eq!(table.default_scene, None);
    }

    #[test]
    fn a_file_with_no_scenes_says_so_rather_than_counting_zero() {
        let scratch = Scratch::new("empty.gltf", br#"{"asset":{"version":"2.0"}}"#);
        let table = scenes_in(scratch.path()).unwrap().unwrap();
        assert_eq!(table.scenes, 0);
        // No range to print, and no index is inside it — which is how the
        // caller ends up refusing `scene = 0` with "declares no scenes".
        assert_eq!(table.indices(), None);
        assert!(!table.contains(0));
    }

    #[test]
    fn a_file_that_is_not_gltf_is_named_as_such() {
        let scratch = Scratch::new("garbage.bin", b"not a model at all");
        let error = scenes_in(scratch.path()).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("neither a glTF binary nor glTF JSON"),
            "{error}"
        );
    }

    #[test]
    fn a_truncated_container_is_a_read_error_not_a_short_count() {
        let bytes = binary_with(r#"{"nodes":[]}"#, None);
        // Cut it inside the JSON chunk: the length still claims the full chunk.
        let scratch = Scratch::new("cut.glb", &bytes[..bytes.len() - 8]);
        let error = scenes_in(scratch.path()).unwrap_err();
        assert!(
            error.to_string().contains("ends inside its JSON chunk"),
            "{error}"
        );
    }

    #[test]
    fn a_container_that_is_not_version_two_is_refused_by_version() {
        let mut bytes = binary_with(r#"{"nodes":[]}"#, None);
        bytes[4..8].copy_from_slice(&1u32.to_le_bytes());
        let scratch = Scratch::new("v1.glb", &bytes);
        let error = scenes_in(scratch.path()).unwrap_err();
        assert!(error.to_string().contains("glTF 1 container"), "{error}");
    }

    #[test]
    fn a_missing_file_is_reported_as_unreadable() {
        let path = std::env::temp_dir().join("midori-gltf-does-not-exist.glb");
        let _ = std::fs::remove_file(&path);
        let error = scenes_in(&path).unwrap_err();
        assert!(error.to_string().contains("cannot be read"), "{error}");
    }
}
