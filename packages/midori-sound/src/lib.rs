//! Official plugin: sound sources in a scene.
//!
//! The plugin owns the scene node kind `sound.wav`, declared in its
//! `akivili.plugin.toml` and interpreted straight from the scene document:
//!
//! ```toml
//! [[nodes]]
//! id = "intro"
//! kind = "sound.wav"
//! [nodes.config]
//! asset = "tone.wav"
//! start = 0.5
//! gain = 0.8
//! loop = false
//! ```
//!
//! A sound is a *source*, not a player: the node says which file, from when,
//! at what gain, and something that owns a device — or a file — mixes the
//! sources and runs the clock. On a build host with no sound card that thing
//! is [`midori play`](https://docs.rs/midori-cli), which mixes every source a
//! scene names into one WAV and paces the video against it.
//!
//! # What this plugin checks, and what it does not
//!
//! It checks what the *document* can be wrong about, while the document is
//! being checked: that `asset` names a file beside the scene, that the file
//! starts with a WAV header whose framing it can read, and that `start` and
//! `gain` are numbers a mixer can use. It does not decode the samples: that
//! needs the reader in `midori-audio`, and a plugin may depend on the plugin
//! contract and Bevy and nothing else (`AGENTS.md`). So a file whose header is
//! right and whose data is truncated passes `midori validate` and fails when it
//! is played — the boundary is stated here rather than hidden, and the failure
//! names the file.
//!
//! The mount leaves a [`SoundNode`] on the node entity and nothing else: there
//! is no device to give it to, and an entity that is not tied to its node is
//! the one thing the mount/refresh contract does not forgive.

#![forbid(unsafe_code)]

use std::path::{Path, PathBuf};

use bevy::app::App;
use bevy::ecs::prelude::{Component, Query};
use midori_plugin::{
    MountCtx, MountError, PluginManifest, RefreshCtx, Refreshed, SceneDocument, SceneNode,
    ScenePlugin, bundled_manifest, parse_config,
};
use serde::Deserialize;

/// The manifest compiled into the plugin.
pub const MANIFEST: &str = include_str!("../akivili.plugin.toml");

/// The configuration of a `sound.wav`. `asset` is the only required key.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoundConfig {
    /// The WAV file, resolved against the scene's directory unless absolute.
    pub asset: String,
    /// When it starts, in seconds from the beginning of the scene's timeline.
    #[serde(default)]
    pub start: f64,
    /// How loud, from 0 to 1.
    #[serde(default = "unity_gain")]
    pub gain: f64,
    /// Whether it starts again when it runs out, for as long as the timeline
    /// lasts.
    #[serde(default)]
    pub repeat: bool,
    /// The bus it is routed to, by the name an `sound.bus` node gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
    /// How far away it stops being loud, in world units: `1 / (1 + d/falloff)`.
    /// Zero — the default — is a sound that does not know where it is.
    #[serde(default)]
    pub falloff: f32,
}

/// The configuration of a `sound.bus`: a named group with its own gain and its
/// own filter.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BusConfig {
    /// The name a `sound.wav` routes to.
    pub name: String,
    /// How loud the bus is, from 0 to 1.
    #[serde(default = "unity_bus")]
    pub gain: f32,
    /// A one-pole low-pass, in hertz. `None` passes everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lowpass: Option<f32>,
}

fn unity_bus() -> f32 {
    1.0
}

impl BusConfig {
    /// Checks what the document can be wrong about.
    pub fn check(&self, node: &SceneNode) -> Result<(), MountError> {
        if self.name.trim().is_empty() {
            return Err(MountError::config(node, "`name` is what a sound routes to"));
        }
        if !self.gain.is_finite() || !(0.0..=1.0).contains(&self.gain) {
            return Err(MountError::config(
                node,
                format!("`gain` is {}, and a bus gain is between 0 and 1", self.gain),
            ));
        }
        if let Some(hz) = self.lowpass
            && (!hz.is_finite() || hz <= 0.0)
        {
            return Err(MountError::config(
                node,
                format!("`lowpass` is {hz}, and a corner frequency is above zero"),
            ));
        }
        Ok(())
    }
}

impl SoundConfig {
    /// Checks the bus and the falloff this sound names.
    pub fn check_place(&self, node: &SceneNode) -> Result<(), MountError> {
        if let Some(bus) = &self.bus
            && bus.trim().is_empty()
        {
            return Err(MountError::config(
                node,
                "`bus` names a bus, and a bus has a name",
            ));
        }
        if !self.falloff.is_finite() || self.falloff < 0.0 {
            return Err(MountError::config(
                node,
                format!(
                    "`falloff` is {}, and a falloff is zero or more",
                    self.falloff
                ),
            ));
        }
        Ok(())
    }
}

/// The gain of a sound that does not say.
fn unity_gain() -> f64 {
    1.0
}

impl Default for SoundConfig {
    fn default() -> Self {
        Self {
            asset: String::new(),
            start: 0.0,
            gain: unity_gain(),
            repeat: false,
            bus: None,
            falloff: 0.0,
        }
    }
}

impl SoundConfig {
    /// The file this configuration names, resolved against `root`.
    pub fn path(&self, root: &Path) -> PathBuf {
        let written = Path::new(&self.asset);
        if written.is_absolute() {
            written.to_path_buf()
        } else {
            root.join(written)
        }
    }

    /// Checks what a document can be wrong about, without reading the samples.
    pub fn check(&self, node: &SceneNode, root: &Path) -> Result<(), MountError> {
        if self.asset.trim().is_empty() {
            return Err(MountError::config(node, "`asset` names a WAV file"));
        }
        if !self.start.is_finite() || self.start < 0.0 {
            return Err(MountError::config(
                node,
                "`start` must be zero or more seconds",
            ));
        }
        if !self.gain.is_finite() || !(0.0..=1.0).contains(&self.gain) {
            return Err(MountError::config(node, "`gain` must be between 0 and 1"));
        }
        let path = self.path(root);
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
        // Only the head of the file: a `fmt ` chunk is at the front of every
        // WAV ever written, and reading 57.6 MB to look at 44 bytes of it is a
        // check that costs more than the thing it checks.
        let header = read_head(&path, HEAD_BYTES).map_err(|error| {
            MountError::config(
                node,
                format!(
                    "`asset` names `{}`, which cannot be read: {error}",
                    path.display()
                ),
            )
        })?;
        wav_header(&header).map_err(|why| {
            MountError::config(
                node,
                format!("`asset` names `{}`, which {why}", path.display()),
            )
        })?;
        Ok(())
    }
}

/// How much of a file is read to find its header.
///
/// A WAV's `fmt ` chunk follows a 12-byte `RIFF` header and comes before the
/// samples, so a file that puts it further along than this is not one a reader
/// should have to seek through.
const HEAD_BYTES: u64 = 64 * 1024;

/// Reads at most `limit` bytes from the front of `path`.
fn read_head(path: &Path, limit: u64) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut head = Vec::new();
    file.by_ref().take(limit).read_to_end(&mut head)?;
    Ok(head)
}

/// What a WAV file's header says: the shape a mixer would play it with.
///
/// Only the header is read here — the plugin does not decode samples (see the
/// module docs). The checks are the ones that catch a file which is not a WAV
/// at all, or a WAV whose declared framing cannot be played.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavHeader {
    /// How many channels the file holds.
    pub channels: u16,
    /// How many frames per second it plays at.
    pub sample_rate: u32,
    /// How many bits each sample is.
    pub bits: u16,
}

/// Reads and checks a WAV header, saying what is wrong with it when it is not
/// a WAV a mixer can play.
pub fn wav_header(bytes: &[u8]) -> Result<WavHeader, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("is not a WAV file (no RIFF/WAVE header)".into());
    }
    let mut at = 12usize;
    let mut header = None;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let size = u32::from_le_bytes([bytes[at + 4], bytes[at + 5], bytes[at + 6], bytes[at + 7]])
            as usize;
        let body = at + 8;
        if id == b"fmt " {
            if size < 16 || body + 16 > bytes.len() {
                return Err("has a `fmt ` chunk that is too short to read".into());
            }
            // The tag decides whether a player can open the file at all: 1 is
            // PCM, 3 is float, and 0xFFFE is "extensible" — a standard wrapper
            // whose subformat says what the samples actually are. Reading it
            // here is the difference between `validate` promising the file can
            // be played and `play` discovering that it cannot.
            let tag = u16::from_le_bytes([bytes[body], bytes[body + 1]]);
            let extensible = tag == 0xFFFE;
            let subformat = if extensible && size >= 40 && body + 26 <= bytes.len() {
                Some(u16::from_le_bytes([bytes[body + 24], bytes[body + 25]]))
            } else {
                None
            };
            if !(tag == 1 || (extensible && subformat == Some(1))) {
                let what = match (tag, subformat) {
                    (0xFFFE, Some(other)) => format!(
                        "declares WAVE_FORMAT_EXTENSIBLE with subformat {other}, and only PCM (1) is played"
                    ),
                    (0xFFFE, None) => "declares WAVE_FORMAT_EXTENSIBLE without the subformat that says what it holds".to_owned(),
                    (tag, _) => format!(
                        "declares format tag {tag} ({}), and only PCM (1) is played",
                        match tag {
                            3 => "IEEE float",
                            6 => "A-law",
                            7 => "mu-law",
                            0x0050 => "MPEG",
                            _ => "not PCM",
                        }
                    ),
                };
                return Err(what);
            }
            let channels = u16::from_le_bytes([bytes[body + 2], bytes[body + 3]]);
            let sample_rate = u32::from_le_bytes([
                bytes[body + 4],
                bytes[body + 5],
                bytes[body + 6],
                bytes[body + 7],
            ]);
            let bits = u16::from_le_bytes([bytes[body + 14], bytes[body + 15]]);
            header = Some(WavHeader {
                channels,
                sample_rate,
                bits,
            });
        }
        // Chunks are padded to an even length.
        at = body + size + (size % 2);
    }
    let header = header.ok_or_else(|| "has no `fmt ` chunk".to_owned())?;
    if header.channels == 0 || header.channels > 8 {
        return Err(format!(
            "declares {} channels, which is not something a mixer plays",
            header.channels
        ));
    }
    if header.sample_rate == 0 || header.sample_rate > 384_000 {
        return Err(format!(
            "declares {} frames a second, which is not a sample rate",
            header.sample_rate
        ));
    }
    if header.bits != 16 {
        return Err(format!(
            "holds {} bit samples, and this build plays 16 bit",
            header.bits
        ));
    }
    Ok(header)
}

/// Marks the entity of a mounted sound node.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub struct SoundNode {
    /// The file, as the document wrote it.
    pub asset: String,
    /// When it starts, in seconds.
    pub start_millis: u64,
    /// The gain in thousandths, so the component is comparable and small.
    pub gain_millis: u32,
}

/// Every bus a scene names, in document order.
///
/// A bus is a named group: a sound routes to it by name, and the mixer applies
/// the group's gain and filter to the sum. The order here is the order the
/// document writes them, which is also the order the mixer sums them in.
pub fn buses_in(scene: &SceneDocument) -> Result<Vec<Bus>, MountError> {
    let mut found = Vec::new();
    for node in scene.walk() {
        if node.kind != "sound.bus" {
            continue;
        }
        let config = parse_config::<BusConfig>(node)?;
        config.check(node)?;
        if found.iter().any(|bus: &Bus| bus.name == config.name) {
            return Err(MountError::config(
                node,
                format!("a bus named `{}` is already declared", config.name),
            ));
        }
        found.push(Bus {
            name: config.name,
            gain: config.gain,
            lowpass_hz: config.lowpass,
        });
    }
    Ok(found)
}

/// One bus of a scene's mix.
#[derive(Debug, Clone, PartialEq)]
pub struct Bus {
    /// The name a sound routes to.
    pub name: String,
    /// How loud the group is, from 0 to 1.
    pub gain: f32,
    /// A one-pole low-pass, when the group has one.
    pub lowpass_hz: Option<f32>,
}

/// A sound the scene names, as the document says it — what a mixer needs before
/// it reads any samples.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// The node the sound belongs to.
    pub node: String,
    /// The file, resolved against the scene's directory.
    pub path: PathBuf,
    /// When it starts, in seconds.
    pub start: f64,
    /// How loud.
    pub gain: f64,
    /// Whether it repeats.
    pub repeat: bool,
    /// The bus it routes to, by name.
    pub bus: Option<String>,
    /// How far away it stops being loud; zero is a sound with no place.
    pub falloff: f32,
}

/// Every `sound.wav` node of `scene`, with its file resolved against `root`.
///
/// The document has already been validated (`midori play` validates before it
/// plays), so a node whose configuration does not parse is reported rather
/// than skipped: a scene that says something the plugin cannot read is not a
/// scene to play half of.
pub fn sources_in(scene: &SceneDocument, root: &Path) -> Result<Vec<Source>, MountError> {
    let mut found = Vec::new();
    for node in scene.walk() {
        if node.kind != "sound.wav" {
            continue;
        }
        let config = parse_config::<SoundConfig>(node)?;
        config.check(node, root)?;
        config.check_place(node)?;
        found.push(Source {
            node: node.id.clone(),
            path: config.path(root),
            start: config.start,
            gain: config.gain,
            repeat: config.repeat,
            bus: config.bus,
            falloff: config.falloff,
        });
    }
    Ok(found)
}

/// The plugin: `sound.wav`.
pub struct SoundPlugin {
    manifest: PluginManifest,
}

impl Default for SoundPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl SoundPlugin {
    /// The plugin, with its compiled-in manifest.
    pub fn new() -> Self {
        Self {
            manifest: bundled_manifest(MANIFEST),
        }
    }
}

impl ScenePlugin for SoundPlugin {
    /// The WAV file the node names, so a pack can carry it.
    fn files(&self, node: &SceneNode) -> Vec<(String, String)> {
        match parse_config::<SoundConfig>(node) {
            Ok(config) if node.kind == "sound.wav" => vec![("asset".to_owned(), config.asset)],
            _ => Vec::new(),
        }
    }
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }

    fn mount(&self, node: &SceneNode, ctx: &mut MountCtx<'_, '_>) -> Result<(), MountError> {
        match node.kind.as_str() {
            "sound.wav" => {
                let root = ctx
                    .world_scope(|world| {
                        world
                            .get_resource::<midori_plugin::SceneAssets>()
                            .map(|assets| assets.root.clone())
                    })
                    .unwrap_or_default();
                let config = parse_config::<SoundConfig>(node)?;
                config.check(node, &root)?;
                config.check_place(node)?;
                ctx.insert(sound_node(&config));
                Ok(())
            }
            // A bus owns nothing in the world: it is a name, a gain and a
            // filter, and the mixer is what reads them. It is checked here so
            // that a bus with no name is refused with the node that has it.
            "sound.bus" => {
                let config = parse_config::<BusConfig>(node)?;
                config.check(node)?;
                Ok(())
            }
            other => Err(MountError::config(
                node,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn refresh(
        &self,
        _was: &SceneNode,
        now: &SceneNode,
        ctx: &mut RefreshCtx<'_, '_>,
    ) -> Result<Refreshed, MountError> {
        match now.kind.as_str() {
            "sound.bus" => {
                let config = parse_config::<BusConfig>(now)?;
                config.check(now)?;
                Ok(Refreshed::NeedsMount)
            }
            "sound.wav" => {
                let root = ctx
                    .world_scope(|world| {
                        world
                            .get_resource::<midori_plugin::SceneAssets>()
                            .map(|assets| assets.root.clone())
                    })
                    .unwrap_or_default();
                let config = parse_config::<SoundConfig>(now)?;
                config.check(now, &root)?;
                ctx.insert(sound_node(&config));
                Ok(Refreshed::Applied)
            }
            other => Err(MountError::config(
                now,
                format!("kind `{other}` is declared by this plugin but not implemented"),
            )),
        }
    }

    fn build(&self, _app: &mut App) {}
}

/// The component a mounted sound node carries.
fn sound_node(config: &SoundConfig) -> SoundNode {
    SoundNode {
        asset: config.asset.clone(),
        start_millis: (config.start * 1000.0).round().max(0.0) as u64,
        gain_millis: (config.gain * 1000.0).round().clamp(0.0, 1000.0) as u32,
    }
}

/// Every node that carries a [`SoundNode`], for a test or a diagnostic.
pub fn mounted(query: &Query<&SoundNode>) -> Vec<SoundNode> {
    query.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::path::PathBuf;

    use midori_plugin::{PluginRegistry, SceneAssets, SceneMount, mount_nodes};

    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("midori-sound-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A 16-bit mono WAV of `millis` of silence at `rate`.
    pub(crate) fn wav(rate: u32, channels: u16, millis: u32) -> Vec<u8> {
        let frames = rate as u64 * u64::from(millis) / 1000;
        let data = (frames * u64::from(channels) * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVE");
        bytes.extend_from_slice(b"fmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        bytes.resize(bytes.len() + data as usize, 0);
        bytes
    }

    fn scene(config: &str) -> SceneDocument {
        SceneDocument::parse(&format!(
            "schema = 1\nid = \"t\"\n[[nodes]]\nid = \"s\"\nkind = \"sound.wav\"\n[nodes.config]\n{config}\n"
        ))
        .unwrap()
    }

    fn mount_in(text: &SceneDocument, root: &Path) -> (bevy::ecs::world::World, SceneMount) {
        let mut registry = PluginRegistry::empty();
        registry.register(SoundPlugin::new()).unwrap();
        let mut world = bevy::ecs::world::World::new();
        world.insert_resource(SceneAssets::new(root));
        let top = world.spawn_empty().id();
        let mount = {
            let mut spawner = bevy::ecs::hierarchy::ChildSpawner::new(&mut world, top);
            mount_nodes(&mut spawner, &text.nodes, &registry)
        };
        (world, mount)
    }

    #[test]
    fn a_sound_mounts_and_says_where_it_starts_and_how_loud() {
        let dir = scratch("mount");
        std::fs::write(dir.join("tone.wav"), wav(48_000, 1, 100)).unwrap();
        let text = scene("asset = \"tone.wav\"\nstart = 0.25\ngain = 0.5");
        let (world, mount) = mount_in(&text, &dir);
        assert!(mount.is_clean(), "{:?}", mount.issues);
        let node = mount.nodes["s"];
        let sound = world.get::<SoundNode>(node).unwrap();
        assert_eq!(sound.asset, "tone.wav");
        assert_eq!(sound.start_millis, 250);
        assert_eq!(sound.gain_millis, 500);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn what_a_document_can_be_wrong_about_is_refused_by_name() {
        let dir = scratch("refused");
        std::fs::write(dir.join("tone.wav"), wav(48_000, 1, 10)).unwrap();
        std::fs::write(dir.join("notes.txt"), b"not a sound").unwrap();
        std::fs::write(dir.join("bad-rate.wav"), wav(0, 1, 10)).unwrap();
        for (config, expected) in [
            ("asset = \"missing.wav\"", "is not a file"),
            ("asset = \"notes.txt\"", "no RIFF/WAVE header"),
            ("asset = \"bad-rate.wav\"", "not a sample rate"),
            ("asset = \"tone.wav\"\nstart = -1.0", "zero or more seconds"),
            ("asset = \"tone.wav\"\ngain = 1.5", "between 0 and 1"),
            ("asset = \"\"", "names a WAV file"),
            ("start = 0.0", "missing field `asset`"),
        ] {
            let text = scene(config);
            let (_, mount) = mount_in(&text, &dir);
            assert_eq!(mount.issues.len(), 1, "{config}: {:?}", mount.issues);
            let message = mount.issues[0].to_string();
            assert!(message.contains(expected), "{config}: {message}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_sources_a_scene_names_are_the_ones_a_mixer_plays() {
        let dir = scratch("sources");
        std::fs::write(dir.join("a.wav"), wav(48_000, 1, 100)).unwrap();
        std::fs::write(dir.join("b.wav"), wav(44_100, 2, 100)).unwrap();
        let text = SceneDocument::parse(
            "schema = 1\nid = \"t\"\n\n[[nodes]]\nid = \"a\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"a.wav\"\nstart = 0.5\n\n[[nodes]]\nid = \"b\"\nkind = \"sound.wav\"\n[nodes.config]\nasset = \"b.wav\"\ngain = 0.25\nrepeat = true\n\n[[nodes]]\nid = \"c\"\nkind = \"shape.rect\"\n",
        )
        .unwrap();
        let sources = sources_in(&text, &dir).unwrap();
        assert_eq!(sources.len(), 2, "only the sound nodes");
        assert_eq!(sources[0].node, "a");
        assert_eq!(sources[0].path, dir.join("a.wav"));
        assert_eq!(sources[0].start, 0.5);
        assert_eq!(sources[1].gain, 0.25);
        assert!(sources[1].repeat);
        // A scene that says something the plugin cannot read is reported, not
        // half-played.
        let broken = scene("asset = \"missing.wav\"");
        assert!(sources_in(&broken, &dir).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_refresh_reads_the_new_start_and_gain_where_the_node_stands() {
        let dir = scratch("refresh");
        std::fs::write(dir.join("tone.wav"), wav(48_000, 1, 10)).unwrap();
        let was = scene("asset = \"tone.wav\"\nstart = 0.0\ngain = 1.0");
        let now = scene("asset = \"tone.wav\"\nstart = 2.0\ngain = 0.25");
        let (mut world, mount) = mount_in(&was, &dir);
        let node = mount.nodes["s"];
        let mut target = world.get_entity_mut(node).unwrap();
        let answer = SoundPlugin::new()
            .refresh(
                &was.nodes[0],
                &now.nodes[0],
                &mut RefreshCtx::for_entity(&mut target),
            )
            .unwrap();
        assert_eq!(answer, Refreshed::Applied);
        let sound = world.get::<SoundNode>(node).unwrap();
        assert_eq!((sound.start_millis, sound.gain_millis), (2000, 250));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_manifest_is_valid_and_the_code_implements_what_it_declares() {
        let plugin = SoundPlugin::new();
        plugin.manifest().validate().unwrap();
        assert_eq!(plugin.manifest().id, "midori-sound");
        let kinds: Vec<&str> = plugin
            .manifest()
            .kinds()
            .iter()
            .map(|k| k.kind.as_str())
            .collect();
        assert_eq!(kinds, ["sound.bus", "sound.wav"]);
        assert!(plugin.owns("sound.wav"));
        assert!(plugin.owns("sound.bus"));
    }

    #[test]
    fn a_header_is_read_by_what_it_declares_not_by_its_length() {
        let header = wav_header(&wav(48_000, 2, 5)).unwrap();
        assert_eq!(
            header,
            WavHeader {
                channels: 2,
                sample_rate: 48_000,
                bits: 16
            }
        );
        // The format tag decides whether a player can open the file at all, and
        // it is two bytes in the header this function already reads.
        let mut float = wav(48_000, 1, 5);
        float[20..22].copy_from_slice(&3u16.to_le_bytes());
        assert!(
            wav_header(&float).unwrap_err().contains("IEEE float"),
            "{:?}",
            wav_header(&float)
        );
        let mut alaw = wav(48_000, 1, 5);
        alaw[20..22].copy_from_slice(&6u16.to_le_bytes());
        assert!(wav_header(&alaw).unwrap_err().contains("A-law"));
        // `WAVE_FORMAT_EXTENSIBLE` is a standard wrapper, not an encoding: with
        // a PCM subformat it is a file every player opens, and this one too.
        let mut extensible = wav(48_000, 1, 5);
        extensible[20..22].copy_from_slice(&0xFFFEu16.to_le_bytes());
        let mut with_subformat = extensible.clone();
        // `fmt ` is 16 bytes for PCM; the extensible form is 40, so it is
        // rewritten with room for the subformat at byte 24 of the chunk body.
        let body = 20usize;
        let mut fmt = Vec::new();
        fmt.extend_from_slice(&0xFFFEu16.to_le_bytes()); // tag
        fmt.extend_from_slice(&1u16.to_le_bytes()); // channels
        fmt.extend_from_slice(&48_000u32.to_le_bytes()); // rate
        fmt.extend_from_slice(&96_000u32.to_le_bytes()); // byte rate
        fmt.extend_from_slice(&2u16.to_le_bytes()); // block align
        fmt.extend_from_slice(&16u16.to_le_bytes()); // bits
        fmt.extend_from_slice(&22u16.to_le_bytes()); // cbSize
        fmt.extend_from_slice(&16u16.to_le_bytes()); // valid bits
        fmt.extend_from_slice(&[0, 0, 0, 0]); // channel mask
        fmt.extend_from_slice(&1u16.to_le_bytes()); // subformat: PCM
        fmt.extend_from_slice(&[0; 14]); // the rest of the GUID
        with_subformat.truncate(12);
        with_subformat.extend_from_slice(b"RIFF");
        with_subformat.clear();
        with_subformat.extend_from_slice(b"RIFF");
        with_subformat.extend_from_slice(&((4 + 8 + fmt.len() + 8) as u32).to_le_bytes());
        with_subformat.extend_from_slice(b"WAVEfmt ");
        with_subformat.extend_from_slice(&(fmt.len() as u32).to_le_bytes());
        with_subformat.extend_from_slice(&fmt);
        with_subformat.extend_from_slice(b"data");
        with_subformat.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            wav_header(&with_subformat).unwrap().sample_rate,
            48_000,
            "extensible PCM is readable"
        );
        // The same wrapper with a float subformat is refused by name.
        let mut float_extensible = with_subformat.clone();
        float_extensible[body + 24..body + 26].copy_from_slice(&3u16.to_le_bytes());
        assert!(
            wav_header(&float_extensible)
                .unwrap_err()
                .contains("subformat 3"),
            "{:?}",
            wav_header(&float_extensible)
        );
        let _ = extensible;
        // A `fmt ` chunk that gives no channels, or no rate, is refused.
        let mut no_channels = wav(48_000, 1, 5);
        no_channels[22..24].copy_from_slice(&0u16.to_le_bytes());
        assert!(wav_header(&no_channels).unwrap_err().contains("channels"));
        // 8-bit and 24-bit are refused by name: this build plays 16.
        let mut eight = wav(48_000, 1, 5);
        eight[34] = 8;
        assert!(wav_header(&eight).unwrap_err().contains("16 bit"));
        // A file that is not a WAV at all.
        assert!(
            wav_header(b"ID3 and then a lot of frames")
                .unwrap_err()
                .contains("RIFF")
        );
        assert!(wav_header(&[]).unwrap_err().contains("RIFF"));
        // A `fmt ` chunk that is not there.
        let mut no_fmt = wav(48_000, 1, 5);
        no_fmt[12..16].copy_from_slice(b"junk");
        assert!(wav_header(&no_fmt).unwrap_err().contains("`fmt ` chunk"));
        // A data chunk before the `fmt ` one is skipped, not confused with it.
        let mut reordered = Vec::new();
        reordered.extend_from_slice(b"RIFF");
        reordered.extend_from_slice(&0u32.to_le_bytes());
        reordered.extend_from_slice(b"WAVE");
        reordered.extend_from_slice(b"data");
        reordered.extend_from_slice(&2u32.to_le_bytes());
        reordered.extend_from_slice(&[0, 0]);
        reordered.extend_from_slice(&wav(48_000, 1, 0)[12..]);
        assert_eq!(wav_header(&reordered).unwrap().sample_rate, 48_000);
    }
}
